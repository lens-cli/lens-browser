use std::cell::RefCell;
use std::collections::HashMap;
use std::pin::pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use url::Url;

use crate::css::ComputedStyle;
use crate::dom_arena::{DomDocument, NodeKind};
use crate::http::{FetchConfig, HttpClient, validate_url};

pub struct PageState {
    pub dom: DomDocument,
    pub http: HttpClient,
    pub url: String,
    pub console: Vec<Value>,
    pub local_storage: HashMap<String, String>,
    pub session_storage: HashMap<String, String>,
    pub fetch_requests: u32,
}

impl PageState {
    pub fn new(dom: DomDocument, http: HttpClient, url: String) -> Self {
        Self {
            dom,
            http,
            url,
            console: Vec::new(),
            local_storage: HashMap::new(),
            session_storage: HashMap::new(),
            fetch_requests: 0,
        }
    }

    pub fn log_console(&mut self, level: &str, text: &str) {
        if self.console.len() >= 500 {
            self.console.remove(0);
        }
        self.console.push(json!({ "level": level, "text": text }));
    }
}

static V8_INIT: std::sync::Once = std::sync::Once::new();

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

fn init_v8() {
    V8_INIT.call_once(|| {
        let platform = v8::new_default_platform(0, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
    });
}

#[derive(Clone, Debug)]
pub struct ModuleSource {
    pub url: String,
    pub code: String,
}

#[derive(Clone, Debug)]
pub struct ScriptSource {
    pub code: String,
    pub name: String,
    pub module: bool,
    pub modules: Vec<ModuleSource>,
}

thread_local! {
    static MODULE_SOURCES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static MODULE_URLS: RefCell<HashMap<i32, String>> = RefCell::new(HashMap::new());
    static MODULE_CACHE: RefCell<HashMap<String, v8::Global<v8::Module>>> = RefCell::new(HashMap::new());
}

struct ModuleStateGuard;

impl Drop for ModuleStateGuard {
    fn drop(&mut self) {
        MODULE_CACHE.with(|cache| cache.borrow_mut().clear());
        MODULE_URLS.with(|urls| urls.borrow_mut().clear());
        MODULE_SOURCES.with(|sources| sources.borrow_mut().clear());
    }
}

fn module_origin<'s>(scope: &v8::PinScope<'s, '_>, name: &str) -> Option<v8::ScriptOrigin<'s>> {
    let resource = v8::String::new(scope, name)?;
    Some(v8::ScriptOrigin::new(
        scope,
        resource.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        true,
        None,
    ))
}

fn module_resolve_callback<'s>(
    context: v8::Local<'s, v8::Context>,
    specifier: v8::Local<'s, v8::String>,
    _import_attributes: v8::Local<'s, v8::FixedArray>,
    referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);
    let raw = specifier.to_rust_string_lossy(scope);
    let referrer_hash = referrer.get_identity_hash().get();
    let Some(base) = MODULE_URLS.with(|urls| urls.borrow().get(&referrer_hash).cloned()) else {
        let message = v8::String::new(scope, "Module referrer is not registered").unwrap();
        scope.throw_exception(message.into());
        return None;
    };
    let resolved = match Url::parse(&base).and_then(|url| url.join(&raw)) {
        Ok(url) => url.to_string(),
        Err(_) => {
            let message = v8::String::new(scope, &format!("Invalid module specifier: {raw}")).unwrap();
            scope.throw_exception(message.into());
            return None;
        }
    };
    let cached = MODULE_CACHE.with(|cache| {
        cache
            .borrow()
            .get(&resolved)
            .map(|global| v8::Local::new(scope, global))
    });
    if let Some(module) = cached {
        return Some(module);
    }
    let Some(code) = MODULE_SOURCES.with(|sources| sources.borrow().get(&resolved).cloned()) else {
        let message = v8::String::new(scope, &format!("Failed to load module: {resolved}")).unwrap();
        scope.throw_exception(message.into());
        return None;
    };
    let Some(code) = v8::String::new(scope, &code) else {
        let message = v8::String::new(scope, &format!("Module source could not be encoded: {resolved}")).unwrap();
        scope.throw_exception(message.into());
        return None;
    };
    let origin = module_origin(scope, &resolved)?;
    let mut source = v8::script_compiler::Source::new(code, Some(&origin));
    let Some(module) = v8::script_compiler::compile_module(scope, &mut source) else {
        return None;
    };
    let hash = module.get_identity_hash().get();
    MODULE_URLS.with(|urls| urls.borrow_mut().insert(hash, resolved.clone()));
    let global = v8::Global::new(scope, module);
    MODULE_CACHE.with(|cache| cache.borrow_mut().insert(resolved, global));
    Some(module)
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

fn skip_js_string(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut index = start + 1;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            index += 2;
            continue;
        }
        index += 1;
        if byte == quote {
            break;
        }
    }
    index.min(bytes.len())
}

fn read_js_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    let quote = bytes[start];
    if quote != b'\'' && quote != b'"' && quote != b'`' {
        return None;
    }
    let mut index = start + 1;
    let mut value = String::new();
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            index += 1;
            if index < bytes.len() {
                value.push(bytes[index] as char);
                index += 1;
            }
            continue;
        }
        if byte == quote {
            return Some((value, index + 1));
        }
        if byte == b'\n' && quote == b'`' {
            value.push('\n');
        } else {
            value.push(byte as char);
        }
        index += 1;
    }
    None
}

fn skip_ws_comments(bytes: &[u8], mut index: usize) -> usize {
    loop {
        while index < bytes.len() && (bytes[index] as char).is_whitespace() {
            index += 1;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'/' {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if index + 1 < bytes.len() && bytes[index] == b'/' && bytes[index + 1] == b'*' {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        break;
    }
    index
}

fn find_from_specifier(bytes: &[u8], mut index: usize) -> Option<(String, usize)> {
    let mut depth = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'/' && index + 1 < bytes.len() && (bytes[index + 1] == b'/' || bytes[index + 1] == b'*') {
            index = skip_ws_comments(bytes, index);
            continue;
        }
        if byte == b'\'' || byte == b'"' || byte == b'`' {
            index = skip_js_string(bytes, index);
            continue;
        }
        if byte == b'{' || byte == b'(' || byte == b'[' {
            depth += 1;
            index += 1;
            continue;
        }
        if byte == b'}' || byte == b')' || byte == b']' {
            depth -= 1;
            if depth < 0 {
                return None;
            }
            index += 1;
            continue;
        }
        if depth == 0 && byte == b';' {
            return None;
        }
        if is_ident_start(byte) {
            let start = index;
            index += 1;
            while index < bytes.len() && is_ident_continue(bytes[index]) {
                index += 1;
            }
            let word = &bytes[start..index];
            if word == b"from" {
                let next = skip_ws_comments(bytes, index);
                if next < bytes.len() && (bytes[next] == b'\'' || bytes[next] == b'"') {
                    if let Some((specifier, end)) = read_js_string(bytes, next) {
                        return Some((specifier, end));
                    }
                }
                continue;
            }
            if depth == 0 && (word == b"import" || word == b"export") {
                return None;
            }
            continue;
        }
        index += 1;
    }
    None
}

pub fn extract_module_specifiers(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut specifiers = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'/' && index + 1 < bytes.len() && (bytes[index + 1] == b'/' || bytes[index + 1] == b'*') {
            index = skip_ws_comments(bytes, index);
            continue;
        }
        if byte == b'\'' || byte == b'"' || byte == b'`' {
            index = skip_js_string(bytes, index);
            continue;
        }
        if !is_ident_start(byte) {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < bytes.len() && is_ident_continue(bytes[index]) {
            index += 1;
        }
        let word = &bytes[start..index];
        if word == b"import" {
            let after = skip_ws_comments(bytes, index);
            if after < bytes.len() && (bytes[after] == b'\'' || bytes[after] == b'"') {
                if let Some((specifier, end)) = read_js_string(bytes, after) {
                    if !specifier.is_empty() {
                        specifiers.push(specifier);
                    }
                    index = end;
                }
            } else if after < bytes.len() && bytes[after] != b'(' {
                if let Some((specifier, end)) = find_from_specifier(bytes, after) {
                    if !specifier.is_empty() {
                        specifiers.push(specifier);
                    }
                    index = end;
                }
            }
        } else if word == b"export" {
            let after = skip_ws_comments(bytes, index);
            if after < bytes.len() && (bytes[after] == b'{' || bytes[after] == b'*') {
                if let Some((specifier, end)) = find_from_specifier(bytes, after) {
                    if !specifier.is_empty() {
                        specifiers.push(specifier);
                    }
                    index = end;
                }
            }
        }
    }
    specifiers
}

macro_rules! js_exception_message {
    ($tc:expr, $fallback:expr) => {{
        let mut message = String::new();
        if let Some(details) = $tc.message() {
            let text = details.get($tc).to_rust_string_lossy($tc);
            if !text.is_empty() {
                message = text;
            }
        }
        if message.is_empty() {
            if let Some(exception) = $tc.exception() {
                if let Some(text) = exception.to_string($tc) {
                    let text = text.to_rust_string_lossy($tc);
                    if !text.is_empty() {
                        message = text;
                    }
                }
            }
        }
        if message.is_empty() {
            message = $fallback.to_string();
        }
        message
    }};
}

pub struct JsRuntime {
    isolate: Option<v8::OwnedIsolate>,
    context: Option<v8::Global<v8::Context>>,
    state: Rc<RefCell<PageState>>,
    script_time_ms: u64,
}

impl Drop for JsRuntime {
    fn drop(&mut self) {
        // Drop the context global while the isolate is still alive.
        self.context.take();
        self.isolate.take();
    }
}

type JsResult<T> = Result<T, String>;

impl JsRuntime {
    pub fn new(state: Rc<RefCell<PageState>>, script_time_ms: u64, max_heap_bytes: u64) -> JsResult<Self> {
        init_v8();
        let max_heap = max_heap_bytes.clamp(8 * 1024 * 1024, 256 * 1024 * 1024) as usize;
        let params = v8::Isolate::create_params().heap_limits(1024 * 1024, max_heap);
        let mut isolate = v8::Isolate::new(params);
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Auto);
        isolate.set_slot(state.clone());
        let context = {
            let scope = pin!(v8::HandleScope::new(&mut isolate));
            let mut scope = scope.init();
            let context = v8::Context::new(&scope, Default::default());
            let scope = &mut v8::ContextScope::new(&mut scope, context);
            let key = v8::String::new(scope, "__lensCall").ok_or_else(|| "V8 bootstrap failed to create key".to_string())?;
            let function = v8::Function::new(scope, chromatin_native_callback)
                .ok_or_else(|| "V8 bootstrap failed to create native bridge".to_string())?;
            let global = context.global(scope);
            if !global.set(scope, key.into(), function.into()).unwrap_or(false) {
                return Err("V8 bootstrap failed to install __lensCall".to_string());
            }
            let source = v8::String::new(scope, BOOTSTRAP_JS).ok_or_else(|| "V8 bootstrap source invalid".to_string())?;
            let script = v8::Script::compile(scope, source, None).ok_or_else(|| "V8 bootstrap compile failed".to_string())?;
            if script.run(scope).is_none() {
                return Err("V8 bootstrap execution failed".to_string());
            }
            v8::Global::new(scope, context)
        };
        Ok(Self {
            isolate: Some(isolate),
            context: Some(context),
            state,
            script_time_ms,
        })
    }

    fn with_context<T>(&mut self, f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> T) -> JsResult<T> {
        let isolate = self.isolate.as_mut().ok_or_else(|| "JS runtime is disposed".to_string())?;
        let context_global = self.context.as_ref().ok_or_else(|| "JS context is disposed".to_string())?;
        let scope = pin!(v8::HandleScope::new(isolate));
        let mut scope = scope.init();
        let context = v8::Local::new(&mut scope, context_global);
        let scope = &mut v8::ContextScope::new(&mut scope, context);
        Ok(f(scope))
    }

    fn start_watchdog(&mut self) -> (Arc<AtomicBool>, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let cancel = Arc::new(AtomicBool::new(false));
        let fired = Arc::new(AtomicBool::new(false));
        let handle = self.isolate.as_ref().map(|isolate| isolate.thread_safe_handle());
        let cancel_clone = cancel.clone();
        let fired_clone = fired.clone();
        let timeout_ms = self.script_time_ms.max(1);
        let join = std::thread::spawn(move || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(timeout_ms) {
                if cancel_clone.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            fired_clone.store(true, Ordering::SeqCst);
            if let Some(handle) = handle {
                let _ = handle.terminate_execution();
            }
        });
        (cancel, fired, join)
    }

    fn stop_watchdog(&mut self, cancel: Arc<AtomicBool>, fired: Arc<AtomicBool>, join: std::thread::JoinHandle<()>) -> bool {
        cancel.store(true, Ordering::SeqCst);
        let _ = join.join();
        if fired.load(Ordering::SeqCst) {
            if let Some(isolate) = self.isolate.as_ref() {
                let _ = isolate.cancel_terminate_execution();
            }
        }
        fired.load(Ordering::SeqCst)
    }

    fn eval_raw(&mut self, source: &str) -> JsResult<String> {
        let (cancel, fired, join) = self.start_watchdog();
        let outcome = self.with_context(|scope| {
            v8::tc_scope!(let tc, scope);
            let code = match v8::String::new(tc, source) {
                Some(code) => code,
                None => return Err("JS source could not be encoded".to_string()),
            };
            let script = match v8::Script::compile(tc, code, None) {
                Some(script) => script,
                None => {
                    let message = js_exception_message!(tc, "SyntaxError");
                    return Err(message);
                }
            };
            match script.run(tc) {
                Some(value) => {
                    let text = match value.to_string(tc) {
                        Some(string) => string.to_rust_string_lossy(tc),
                        None => String::new(),
                    };
                    Ok(text)
                }
                None => Err(js_exception_message!(tc, "JavaScript error")),
            }
        });
        let terminated = self.stop_watchdog(cancel, fired, join);
        if self.isolate.is_none() {
            return Err("JS runtime is disposed".to_string());
        }
        let outcome = match outcome {
            Ok(inner) => inner,
            Err(err) => Err(err),
        };
        if terminated || outcome.as_ref().err().map(|msg| msg.contains("terminated")).unwrap_or(false) {
            return Err("js_timeout: script exceeded the configured execution time cap".to_string());
        }
        outcome
    }

    pub fn execute_script(&mut self, source: &str) -> JsResult<()> {
        self.eval_raw(source).map(|_| ())
    }

    fn eval_module(&mut self, script: &ScriptSource) -> JsResult<()> {
        MODULE_SOURCES.with(|sources| {
            let mut map = sources.borrow_mut();
            for module in &script.modules {
                map.insert(module.url.clone(), module.code.clone());
            }
            map.insert(script.name.clone(), script.code.clone());
        });
        let (cancel, fired, join) = self.start_watchdog();
        let outcome = self.with_context(|scope| {
            v8::tc_scope!(let tc, scope);
            let code = match v8::String::new(tc, &script.code) {
                Some(code) => code,
                None => return Err("Module source could not be encoded".to_string()),
            };
            let origin = match module_origin(tc, &script.name) {
                Some(origin) => origin,
                None => return Err("Module origin could not be created".to_string()),
            };
            let mut source = v8::script_compiler::Source::new(code, Some(&origin));
            let module = match v8::script_compiler::compile_module(tc, &mut source) {
                Some(module) => module,
                None => return Err(js_exception_message!(tc, "SyntaxError")),
            };
            let hash = module.get_identity_hash().get();
            MODULE_URLS.with(|urls| urls.borrow_mut().insert(hash, script.name.clone()));
            let global = v8::Global::new(tc, module);
            MODULE_CACHE.with(|cache| cache.borrow_mut().insert(script.name.clone(), global));
            match module.instantiate_module(tc, module_resolve_callback) {
                Some(true) => {}
                _ => return Err(js_exception_message!(tc, "Module instantiation failed")),
            }
            if module.is_graph_async() {
                return Err("top-level await is not supported in lite modules".to_string());
            }
            match module.evaluate(tc) {
                Some(_) => Ok(()),
                None => Err(js_exception_message!(tc, "Module evaluation failed")),
            }
        });
        let terminated = self.stop_watchdog(cancel, fired, join);
        if self.isolate.is_none() {
            return Err("JS runtime is disposed".to_string());
        }
        if terminated {
            return Err("js_timeout: script exceeded the configured execution time cap".to_string());
        }
        match outcome {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) if err.contains("terminated") => {
                Err("js_timeout: script exceeded the configured execution time cap".to_string())
            }
            Ok(Err(err)) => Err(err),
            Err(err) => Err(err),
        }
    }

    pub fn load_document_scripts(&mut self, scripts: &[ScriptSource]) -> JsResult<()> {
        let _module_guard = ModuleStateGuard;
        for script in scripts {
            if script.code.trim().is_empty() {
                continue;
            }
            let result = if script.module {
                self.eval_module(script)
            } else {
                self.eval_raw(&script.code).map(|_| ())
            };
            match result {
                Ok(()) => {}
                Err(err) if err.starts_with("js_timeout:") => return Err(err),
                Err(err) => {
                    let mut state = self.state.borrow_mut();
                    state.log_console("error", &format!("{}: {err}", script.name));
                }
            }
        }
        Ok(())
    }

    pub fn run_event_loop(&mut self, max_ms: u64, max_callbacks: u32) -> JsResult<()> {
        let _ = self.eval_raw("__lensSetReadyState('interactive'); __lensFireDocumentEvent('DOMContentLoaded');");
        let _ = self.eval_raw("__lensFlushMicrotasks();");
        let started = Instant::now();
        let mut callbacks = 0u32;
        loop {
            let ran_text = self.eval_raw("__lensRunDueTimers(__lensNow())")?;
            let ran: u32 = ran_text.trim().parse().unwrap_or(0);
            callbacks = callbacks.saturating_add(ran);
            let _ = self.eval_raw("__lensFlushMicrotasks();");
            if ran > 0 && callbacks >= max_callbacks {
                break;
            }
            if started.elapsed() >= Duration::from_millis(max_ms) {
                break;
            }
            let next_text = self.eval_raw("__lensNextTimerDue()")?;
            let next_due: f64 = next_text.trim().parse().unwrap_or(-1.0);
            if next_due < 0.0 {
                break;
            }
            let now = now_ms();
            if next_due > now {
                let remaining = max_ms.saturating_sub(started.elapsed().as_millis() as u64);
                if remaining == 0 {
                    break;
                }
                let wait = (next_due - now).min(remaining as f64).min(50.0);
                if wait > 0.0 {
                    std::thread::sleep(Duration::from_millis(wait.ceil() as u64));
                }
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let _ = self.eval_raw("__lensSetReadyState('complete'); __lensFireDocumentEvent('load'); __lensFlushMicrotasks();");
        Ok(())
    }

    pub fn dispatch_event(&mut self, node: usize, event_type: &str) -> JsResult<()> {
        let expression = format!(
            "__lensDispatchEvent({node}, {})",
            serde_json::to_string(event_type).unwrap_or_else(|_| "\"click\"".to_string())
        );
        self.eval_raw(&expression).map(|_| ())
    }

    pub fn evaluate_value(&mut self, expression: &str) -> JsResult<Value> {
        let wrapped = format!("JSON.stringify((() => ({expression}))())");
        let raw = self.eval_raw(&wrapped)?;
        if raw.trim() == "undefined" || raw.trim().is_empty() {
            return Ok(json!({ "type": "undefined" }));
        }
        match serde_json::from_str::<Value>(&raw) {
            Ok(value) => Ok(json!({ "type": value_type(&value), "value": value })),
            Err(_) => Ok(json!({ "type": "string", "value": raw })),
        }
    }

    pub fn evaluate_expression(&mut self, expression: &str) -> JsResult<Value> {
        let wrapped = format!("JSON.stringify((() => ({expression}))())");
        let raw = self.eval_raw(&wrapped)?;
        if raw.trim() == "undefined" {
            return Ok(json!({ "type": "undefined" }));
        }
        match serde_json::from_str::<Value>(&raw) {
            Ok(value) => {
                let kind = value_type(&value);
                let mut out = json!({ "type": kind });
                if kind != "undefined" {
                    out["value"] = value;
                }
                Ok(out)
            }
            Err(_) => Ok(json!({ "type": "undefined" })),
        }
    }

    pub fn evaluate_awaitable(&mut self, expression: &str) -> JsResult<Value> {
        let expr_json = serde_json::to_string(expression).unwrap_or_else(|_| "\"\"".to_string());
        let source = format!(
            "(() => {{ try {{ var __v = (0, eval)({expr_json}); }} catch (e) {{ window.__lensEvalState = {{ status: 'error', message: String(e && e.message ? e.message : e) }}; return; }} if (__v && typeof __v.then === 'function') {{ window.__lensEvalState = {{ status: 'pending' }}; __v.then(function(v){{ window.__lensEvalState = {{ status: 'ok', valueJson: JSON.stringify(v === undefined ? null : v) }}; }}, function(e){{ window.__lensEvalState = {{ status: 'error', message: String(e && e.message ? e.message : e) }}; }}); }} else if (typeof __v === 'undefined') {{ window.__lensEvalState = {{ status: 'ok', undefined: true }}; }} else {{ window.__lensEvalState = {{ status: 'ok', valueJson: JSON.stringify(__v) }}; }} }})()"
        );
        let _ = self.eval_raw(&source)?;
        let started = Instant::now();
        loop {
            let state_raw = self.eval_raw("JSON.stringify(window.__lensEvalState || {status:'pending'})")?;
            let state: Value = serde_json::from_str(&state_raw).unwrap_or_else(|_| json!({ "status": "pending" }));
            match state.get("status").and_then(Value::as_str).unwrap_or("pending") {
                "ok" => {
                    if state.get("undefined").and_then(Value::as_bool) == Some(true) {
                        return Ok(json!({ "type": "undefined" }));
                    }
                    let value_json = state.get("valueJson").and_then(Value::as_str).unwrap_or("null");
                    let value: Value = serde_json::from_str(value_json).unwrap_or(Value::Null);
                    return Ok(json!({ "type": value_type(&value), "value": value }));
                }
                "error" => {
                    return Err(state
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("JavaScript error")
                        .to_string());
                }
                _ => {}
            }
            let _ = self.eval_raw("__lensFlushMicrotasks()");
            if started.elapsed() > Duration::from_millis(3000) {
                return Err("js_timeout: promise did not settle".to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn set_ready_state(&mut self, state: &str) -> JsResult<()> {
        self.eval_raw(&format!("__lensSetReadyState({});", serde_json::to_string(state).unwrap_or_else(|_| "\"complete\"".to_string()))).map(|_| ())
    }
}

fn value_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) | Value::Object(_) => "object",
    }
}

fn chromatin_native_callback(
    scope: &mut v8::PinScope,
    args: v8::FunctionCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let state = match scope.get_slot::<Rc<RefCell<PageState>>>() {
        Some(state) => state.clone(),
        None => {
            let message = json!({ "ok": false, "code": "js_bridge", "message": "Page state unavailable" }).to_string();
            if let Some(value) = v8::String::new(scope, &message) {
                rv.set(value.into());
            }
            return;
        }
    };
    let op = args
        .get(0)
        .to_string(scope)
        .map(|value| value.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let payload = args
        .get(1)
        .to_string(scope)
        .map(|value| value.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "{}".to_string());
    let response = dispatch_native(&state, &op, &payload);
    if let Some(value) = v8::String::new(scope, &response) {
        rv.set(value.into());
    }
}

fn ok(value: Value) -> String {
    json!({ "ok": true, "value": value }).to_string()
}

fn err(code: &str, message: impl Into<String>) -> String {
    json!({ "ok": false, "code": code, "message": message.into() }).to_string()
}

fn arg_u64(payload: &Value, key: &str) -> Option<u64> {
    payload.get(key).and_then(Value::as_u64)
}

fn arg_str<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

fn check_epoch(state: &PageState, payload: &Value) -> Result<(), String> {
    let epoch = arg_u64(payload, "epoch").unwrap_or(u64::MAX);
    if epoch != state.dom.epoch as u64 {
        return Err(err(
            "stale_document",
            "DOM handle is stale because the document was replaced.",
        ));
    }
    Ok(())
}

fn origin_of(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn url_to_json(url: &Url) -> Value {
    let host = match (url.host_str(), url.port()) {
        (Some(host), Some(port)) => format!("{host}:{port}"),
        (Some(host), None) => host.to_string(),
        _ => String::new(),
    };
    json!({
        "href": url.as_str(),
        "origin": origin_of(url),
        "protocol": format!("{}:", url.scheme()),
        "host": host,
        "hostname": url.host_str().unwrap_or(""),
        "port": url.port().map(|port| port.to_string()).unwrap_or_default(),
        "pathname": url.path(),
        "search": url.query().map(|query| format!("?{query}")).unwrap_or_default(),
        "hash": url.fragment().map(|fragment| format!("#{fragment}")).unwrap_or_default(),
        "username": url.username(),
        "password": url.password().unwrap_or(""),
    })
}

fn is_simple_header(name: &str, value: &str) -> bool {
    match name {
        "accept" | "accept-language" | "content-language" | "range" => true,
        "content-type" => {
            let lower = value.to_ascii_lowercase();
            let value = lower.split(';').next().unwrap_or("").trim();
            matches!(value, "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
        }
        _ => false,
    }
}

fn dispatch_native(state: &Rc<RefCell<PageState>>, op: &str, payload_text: &str) -> String {
    let payload: Value = serde_json::from_str(payload_text).unwrap_or_else(|_| json!({}));
    match dispatch_native_inner(state, op, &payload) {
        Ok(value) => ok(value),
        Err(message) => message,
    }
}

fn dispatch_native_inner(state: &Rc<RefCell<PageState>>, op: &str, payload: &Value) -> Result<Value, String> {
    match op {
        "now" => Ok(json!(now_ms())),
        "console" => {
            let level = arg_str(payload, "level").unwrap_or("log");
            let text = arg_str(payload, "text").unwrap_or("");
            state.borrow_mut().log_console(level, text);
            Ok(Value::Null)
        }
        "location" => {
            let state = state.borrow();
            let url = Url::parse(&state.url).ok();
            match url {
                Some(url) => Ok(url_to_json(&url)),
                None => Ok(json!({ "href": state.url, "origin": "null", "protocol": "", "host": "", "hostname": "", "port": "", "pathname": "", "search": "", "hash": "", "username": "", "password": "" })),
            }
        }
        "urlResolve" => {
            let input = arg_str(payload, "input").unwrap_or("");
            let base = arg_str(payload, "base").unwrap_or("");
            let parsed = if base.is_empty() {
                Url::parse(input)
            } else {
                Url::parse(base).and_then(|base| base.join(input))
            };
            match parsed {
                Ok(url) => Ok(url_to_json(&url)),
                Err(_) => Err(err("invalid_url", format!("Invalid URL: {input}"))),
            }
        }
        "historyPush" => {
            let raw = arg_str(payload, "url").unwrap_or("");
            let mut state = state.borrow_mut();
            let base = Url::parse(&state.url).map_err(|_| err("history_error", "Current page URL is invalid"))?;
            let target = Url::parse(raw).or_else(|_| base.join(raw)).map_err(|_| err("history_error", format!("Invalid history URL: {raw}")))?;
            if target.origin() != base.origin() {
                return Err(err("security_error", "history URL must be same-origin"));
            }
            if target.scheme() != "http" && target.scheme() != "https" {
                return Err(err("history_error", "history URL must use http or https"));
            }
            state.url = target.to_string();
            Ok(url_to_json(&target))
        }
        "cookieGet" => {
            let state = state.borrow();
            let url = Url::parse(&state.url).map_err(|_| err("cookie_error", "Current URL is invalid"))?;
            Ok(json!(state.http.cookies.document_cookie(&url)))
        }
        "cookieSet" => {
            let value = arg_str(payload, "value").unwrap_or("");
            let mut state = state.borrow_mut();
            let url = Url::parse(&state.url).map_err(|_| err("cookie_error", "Current URL is invalid"))?;
            state.http.cookies.set_document_cookie(&url, value);
            Ok(Value::Null)
        }
        "storageGet" => {
            let kind = arg_str(payload, "kind").unwrap_or("local");
            let key = arg_str(payload, "key").unwrap_or("");
            let state = state.borrow();
            let map = if kind == "session" { &state.session_storage } else { &state.local_storage };
            Ok(match map.get(key) {
                Some(value) => json!(value),
                None => Value::Null,
            })
        }
        "storageSet" => {
            let kind = arg_str(payload, "kind").unwrap_or("local");
            let key = arg_str(payload, "key").unwrap_or("");
            let value = arg_str(payload, "value").unwrap_or("");
            let mut state = state.borrow_mut();
            let map = if kind == "session" { &mut state.session_storage } else { &mut state.local_storage };
            map.insert(key.to_string(), value.to_string());
            Ok(Value::Null)
        }
        "storageRemove" => {
            let kind = arg_str(payload, "kind").unwrap_or("local");
            let key = arg_str(payload, "key").unwrap_or("");
            let mut state = state.borrow_mut();
            let map = if kind == "session" { &mut state.session_storage } else { &mut state.local_storage };
            map.remove(key);
            Ok(Value::Null)
        }
        "storageClear" => {
            let kind = arg_str(payload, "kind").unwrap_or("local");
            let mut state = state.borrow_mut();
            let map = if kind == "session" { &mut state.session_storage } else { &mut state.local_storage };
            map.clear();
            Ok(Value::Null)
        }
        "storageKeys" => {
            let kind = arg_str(payload, "kind").unwrap_or("local");
            let state = state.borrow();
            let map = if kind == "session" { &state.session_storage } else { &state.local_storage };
            Ok(json!(map.keys().cloned().collect::<Vec<_>>()))
        }
        "fetch" => dispatch_fetch(state, payload),
        "dom" => dispatch_dom(state, payload),
        other => Err(err("unknown_bridge_op", format!("Unknown bridge operation: {other}"))),
    }
}

fn query_all_in(doc: &DomDocument, root: Option<usize>, selector: &str) -> Vec<usize> {
    let mut results = Vec::new();
    if let Some(root) = root {
        if let Some(node) = doc.node(root) {
            for child in &node.children {
                doc.walk_elements(*child, &mut |id| {
                    if crate::css::matches_selector(doc, id, selector) {
                        results.push(id);
                    }
                });
            }
        }
    } else {
        doc.walk_elements(doc.root, &mut |id| {
            if crate::css::matches_selector(doc, id, selector) {
                results.push(id);
            }
        });
    }
    results
}

fn style_to_json(style: &ComputedStyle) -> Value {
    json!({
        "display": style.display,
        "visibility": style.visibility,
        "position": style.position,
        "color": style.color,
        "backgroundColor": style.background_color,
        "width": crate::css::length_css(style.width, style.width_percent),
        "height": style.height.map(|value| format!("{value}px")).unwrap_or_else(|| "auto".to_string()),
        "maxWidth": crate::css::length_css(style.max_width, style.max_width_percent),
        "boxSizing": style.box_sizing,
        "fontSize": format!("{}px", style.font_size),
        "padding": format!("{}px {}px {}px {}px", style.padding_top, style.padding_right, style.padding_bottom, style.padding_left),
        "margin": format!("{}px {}px {}px {}px", style.margin_top, style.margin_right, style.margin_bottom, style.margin_left),
        "borderWidth": format!("{}px", style.border_width),
        "borderColor": style.border_color,
    })
}

fn style_declaration_set(doc: &mut DomDocument, node: usize, name: &str, value: &str) -> Result<(), String> {
    let lower_name = name.trim().to_ascii_lowercase();
    let existing = doc.attr(node, "style").unwrap_or("").to_string();
    let mut declarations: Vec<(String, String)> = existing
        .split(';')
        .filter_map(|part| {
            let (key, value) = part.split_once(':')?;
            let key = key.trim().to_string();
            if key.is_empty() {
                None
            } else {
                Some((key, value.trim().to_string()))
            }
        })
        .collect();
    if value.trim().is_empty() {
        declarations.retain(|(key, _)| key.to_ascii_lowercase() != lower_name);
    } else if let Some(entry) = declarations.iter_mut().find(|(key, _)| key.to_ascii_lowercase() == lower_name) {
        entry.1 = value.trim().to_string();
    } else {
        declarations.push((lower_name, value.trim().to_string()));
    }
    let serialized = declarations
        .iter()
        .map(|(key, value)| format!("{key}: {value}"))
        .collect::<Vec<_>>()
        .join("; ");
    if serialized.is_empty() {
        doc.remove_attr(node, "style")?;
    } else {
        doc.set_attr(node, "style", &serialized)?;
    }
    Ok(())
}

fn style_declaration_get(doc: &DomDocument, node: usize, name: &str) -> String {
    let wanted = name.trim().to_ascii_lowercase();
    doc.attr(node, "style")
        .unwrap_or("")
        .split(';')
        .filter_map(|part| {
            let (key, value) = part.split_once(':')?;
            if key.trim().to_ascii_lowercase() == wanted {
                Some(value.trim().to_string())
            } else {
                None
            }
        })
        .last()
        .unwrap_or_default()
}

fn dispatch_dom(state: &Rc<RefCell<PageState>>, payload: &Value) -> Result<Value, String> {
    let op = arg_str(payload, "op").unwrap_or("");
    let mut guard = state.borrow_mut();
    if op == "epoch" {
        return Ok(json!(guard.dom.epoch));
    }
    check_epoch(&guard, payload)?;
    let dom = &mut guard.dom;
    let node = || -> Result<usize, String> {
        arg_u64(payload, "node").map(|value| value as usize).ok_or_else(|| err("invalid_handle", "Missing node handle"))
    };
    match op {
        "nodeType" => {
            let id = node()?;
            let kind = match dom.node(id).map(|item| &item.kind) {
                Some(NodeKind::Document) => 9,
                Some(NodeKind::Element { .. }) => 1,
                Some(NodeKind::Text(_)) => 3,
                Some(NodeKind::Comment(_)) => 8,
                None => return Err(err("invalid_handle", "Invalid node handle")),
            };
            Ok(json!(kind))
        }
        "tagName" => {
            let id = node()?;
            Ok(match dom.tag_name(id) {
                Some(tag) => json!(tag.to_ascii_uppercase()),
                None => Value::Null,
            })
        }
        "getAttribute" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            Ok(match dom.attr(id, name) {
                Some(value) => json!(value),
                None => Value::Null,
            })
        }
        "setAttribute" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            let value = arg_str(payload, "value").unwrap_or("");
            dom.set_attr(id, name, value)?;
            Ok(Value::Null)
        }
        "removeAttribute" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            dom.remove_attr(id, name)?;
            Ok(Value::Null)
        }
        "hasAttribute" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            Ok(json!(dom.has_attr(id, name)))
        }
        "matches" => {
            let id = node()?;
            let selector = arg_str(payload, "selector").unwrap_or("");
            Ok(json!(crate::css::matches_selector(dom, id, selector)))
        }
        "closest" => {
            let id = node()?;
            let selector = arg_str(payload, "selector").unwrap_or("");
            let mut current = Some(id);
            let mut found = Value::Null;
            while let Some(candidate) = current {
                if crate::css::matches_selector(dom, candidate, selector) {
                    found = json!(candidate as u64);
                    break;
                }
                current = dom.node(candidate).and_then(|item| item.parent);
            }
            Ok(found)
        }
        "layoutBox" => {
            let id = node()?;
            let layout = crate::layout::compute_layout(dom, 800.0).ok();
            let Some(item) = layout.as_ref().and_then(|layout| layout.box_for(id)) else {
                return Ok(Value::Null);
            };
            let border = item.style.border_width;
            let inner_w = (item.width - 2.0 * border).max(0.0);
            let inner_h = (item.height - 2.0 * border).max(0.0);
            Ok(json!({
                "x": item.x,
                "y": item.y,
                "width": item.width,
                "height": item.height,
                "visible": item.visible,
                "offsetWidth": item.width.round(),
                "offsetHeight": item.height.round(),
                "offsetLeft": item.x.round(),
                "offsetTop": item.y.round(),
                "clientWidth": inner_w.round(),
                "clientHeight": inner_h.round(),
                "scrollWidth": inner_w.round(),
                "scrollHeight": inner_h.round(),
            }))
        }
        "elementFromPoint" => {
            let x = payload.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = payload.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let layout = crate::layout::compute_layout(dom, 800.0).ok();
            Ok(layout
                .and_then(|layout| layout.hit_test(x, y))
                .map(|id| json!(id as u64))
                .unwrap_or(Value::Null))
        }
        "getProperty" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            Ok(match name {
                "textContent" | "innerText" => json!(dom.text_content(id)),
                "innerHTML" => json!(dom.inner_html(id)),
                "outerHTML" => json!(dom.outer_html(id)),
                "value" => json!(dom.attr(id, "value").unwrap_or("")),
                "checked" => json!(dom.has_attr(id, "checked")),
                "disabled" => json!(dom.has_attr(id, "disabled")),
                "hidden" => json!(dom.has_attr(id, "hidden")),
                "type" => {
                    let value = dom.attr(id, "type").map(str::to_string).unwrap_or_else(|| {
                        if dom.tag_name(id) == Some("input") { "text".to_string() } else { String::new() }
                    });
                    json!(value)
                }
                "name" | "id" | "placeholder" | "href" | "src" | "title" | "alt" | "className" | "class" => {
                    let attr_name = if name == "className" { "class" } else { name };
                    json!(dom.attr(id, attr_name).unwrap_or(""))
                }
                other => json!(dom.attr(id, other).unwrap_or("")),
            })
        }
        "setProperty" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            let value = payload.get("value").cloned().unwrap_or(Value::Null);
            match name {
                "textContent" | "innerText" => {
                    dom.set_text_content(id, value.as_str().unwrap_or(""))?;
                }
                "innerHTML" => {
                    dom.set_inner_html(id, value.as_str().unwrap_or(""))?;
                }
                "checked" | "disabled" | "hidden" => {
                    let truthy = value.as_bool().unwrap_or_else(|| !value.is_null() && value != json!(0) && value != json!(""));
                    let attr_name = if name == "hidden" { "hidden" } else { name };
                    if truthy {
                        dom.set_attr(id, attr_name, "")?;
                    } else {
                        dom.remove_attr(id, attr_name)?;
                    }
                }
                "value" => {
                    let text = match &value {
                        Value::String(text) => text.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    dom.set_attr(id, "value", &text)?;
                }
                "className" | "class" => {
                    dom.set_attr(id, "class", value.as_str().unwrap_or(""))?;
                }
                other => {
                    let text = match &value {
                        Value::String(text) => text.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    let attr_name = if other == "htmlFor" { "for" } else { other };
                    dom.set_attr(id, attr_name, &text)?;
                }
            }
            Ok(Value::Null)
        }
        "createElement" => {
            let tag = arg_str(payload, "tag").unwrap_or("");
            if tag.is_empty() || tag.chars().any(|ch| !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_') {
                return Err(err("invalid_character", "Invalid element tag name"));
            }
            Ok(json!(dom.create_element(tag) as u64))
        }
        "createTextNode" => Ok(json!(dom.create_text(arg_str(payload, "text").unwrap_or("")) as u64)),
        "createComment" => Ok(json!(dom.create_comment(arg_str(payload, "text").unwrap_or("")) as u64)),
        "getById" => {
            let wanted = arg_str(payload, "id").unwrap_or("");
            Ok(dom.get_element_by_id(wanted).map(|id| json!(id as u64)).unwrap_or(Value::Null))
        }
        "querySelector" => {
            let selector = arg_str(payload, "selector").unwrap_or("");
            let root = arg_u64(payload, "root").map(|value| value as usize);
            Ok(query_all_in(dom, root, selector).into_iter().next().map(|id| json!(id as u64)).unwrap_or(Value::Null))
        }
        "querySelectorAll" => {
            let selector = arg_str(payload, "selector").unwrap_or("");
            let root = arg_u64(payload, "root").map(|value| value as usize);
            Ok(json!(query_all_in(dom, root, selector).into_iter().map(|id| id as u64).collect::<Vec<_>>()))
        }
        "appendChild" => {
            let parent = arg_u64(payload, "parent").ok_or_else(|| err("invalid_handle", "Missing parent"))? as usize;
            let child = arg_u64(payload, "child").ok_or_else(|| err("invalid_handle", "Missing child"))? as usize;
            dom.append_child(parent, child).map_err(|message| err("hierarchy_error", message))?;
            Ok(json!(child as u64))
        }
        "insertBefore" => {
            let parent = arg_u64(payload, "parent").ok_or_else(|| err("invalid_handle", "Missing parent"))? as usize;
            let new_node = arg_u64(payload, "node").ok_or_else(|| err("invalid_handle", "Missing node"))? as usize;
            let reference = arg_u64(payload, "reference").map(|value| value as usize);
            dom.insert_before(parent, new_node, reference)
                .map_err(|message| err("hierarchy_error", message))?;
            Ok(json!(new_node as u64))
        }
        "removeChild" => {
            let parent = arg_u64(payload, "parent").ok_or_else(|| err("invalid_handle", "Missing parent"))? as usize;
            let child = arg_u64(payload, "child").ok_or_else(|| err("invalid_handle", "Missing child"))? as usize;
            dom.remove_child(parent, child).map_err(|message| err("not_found", message))?;
            Ok(json!(child as u64))
        }
        "remove" => {
            let id = node()?;
            dom.remove_node(id)?;
            Ok(Value::Null)
        }
        "childNodes" => {
            let id = node()?;
            Ok(json!(dom.node(id).map(|item| item.children.iter().map(|child| *child as u64).collect::<Vec<_>>()).unwrap_or_default()))
        }
        "children" => {
            let id = node()?;
            Ok(json!(dom.element_children(id).into_iter().map(|child| child as u64).collect::<Vec<_>>()))
        }
        "parentNode" => {
            let id = node()?;
            Ok(dom.node(id).and_then(|item| item.parent).map(|id| json!(id as u64)).unwrap_or(Value::Null))
        }
        "parentElement" => {
            let id = node()?;
            let parent = dom.node(id).and_then(|item| item.parent);
            Ok(parent
                .filter(|parent| dom.tag_name(*parent).is_some())
                .map(|id| json!(id as u64))
                .unwrap_or(Value::Null))
        }
        "firstChild" => {
            let id = node()?;
            Ok(dom.node(id).and_then(|item| item.children.first().copied()).map(|id| json!(id as u64)).unwrap_or(Value::Null))
        }
        "lastChild" => {
            let id = node()?;
            Ok(dom.node(id).and_then(|item| item.children.last().copied()).map(|id| json!(id as u64)).unwrap_or(Value::Null))
        }
        "nextSibling" => {
            let id = node()?;
            Ok(dom.next_sibling(id).map(|id| json!(id as u64)).unwrap_or(Value::Null))
        }
        "previousSibling" => {
            let id = node()?;
            Ok(dom.previous_sibling(id).map(|id| json!(id as u64)).unwrap_or(Value::Null))
        }
        "styleGet" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            Ok(json!(style_declaration_get(dom, id, name)))
        }
        "styleSet" => {
            let id = node()?;
            let name = arg_str(payload, "name").unwrap_or("");
            let value = arg_str(payload, "value").unwrap_or("");
            style_declaration_set(dom, id, name, value)?;
            Ok(Value::Null)
        }
        "getTitle" => Ok(json!(crate::dom::extract_title_doc(dom))),
        "setTitle" => {
            let title = arg_str(payload, "title").unwrap_or("");
            let mut title_node = None;
            dom.walk_elements(dom.root, &mut |id| {
                if title_node.is_none() && dom.tag_name(id) == Some("title") {
                    title_node = Some(id);
                }
            });
            if let Some(id) = title_node {
                dom.set_text_content(id, title)?;
            } else {
                let head = dom.head();
                if let Some(head) = head {
                    let id = dom.create_element("title");
                    dom.set_text_content(id, title)?;
                    dom.append_child(head, id)?;
                }
            }
            Ok(Value::Null)
        }
        "body" => Ok(dom.body().map(|id| json!(id as u64)).unwrap_or(Value::Null)),
        "head" => Ok(dom.head().map(|id| json!(id as u64)).unwrap_or(Value::Null)),
        "documentElement" => Ok(dom.document_element().map(|id| json!(id as u64)).unwrap_or(Value::Null)),
        "computedStyle" => {
            let id = node()?;
            let style = crate::layout::compute_styles(dom).remove(&id);
            Ok(style.map(|style| style_to_json(&style)).unwrap_or_else(|| json!({})))
        }
        "clearDocument" => {
            let old_epoch = dom.epoch;
            *dom = DomDocument::empty(old_epoch + 1);
            Ok(json!(dom.epoch))
        }
        "loadDocument" => {
            let html = arg_str(payload, "html").unwrap_or("");
            let old_epoch = dom.epoch;
            *dom = DomDocument::parse(html, old_epoch + 1);
            Ok(json!(dom.epoch))
        }
        other => Err(err("unknown_dom_op", format!("Unknown DOM operation: {other}"))),
    }
}

fn header_lower(headers: &Value, name: &str) -> Option<String> {
    headers.as_object().and_then(|map| {
        map.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .and_then(|(_, value)| value.as_str().map(str::to_string))
    })
}

fn cors_allow_origin(headers: &Value, origin: &str, credentials_include: bool) -> bool {
    let Some(allow) = header_lower(headers, "access-control-allow-origin") else {
        return false;
    };
    let allow = allow.trim().to_string();
    if credentials_include {
        allow == origin
    } else {
        allow == "*" || allow == origin
    }
}

fn split_header_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|item| item.trim().to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect()
}

fn dispatch_fetch(state: &Rc<RefCell<PageState>>, payload: &Value) -> Result<Value, String> {
    let raw_url = arg_str(payload, "url").unwrap_or("");
    if raw_url.is_empty() {
        return Err(err("fetch_failed", "Failed to fetch: empty URL"));
    }
    let method = arg_str(payload, "method").unwrap_or("GET").to_ascii_uppercase();
    let credentials = arg_str(payload, "credentials").unwrap_or("same-origin");
    let body = payload.get("body").and_then(Value::as_str).map(str::to_string);
    let mut extra_headers: Vec<(String, String)> = Vec::new();
    if let Some(headers) = payload.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            extra_headers.push((name.clone(), text));
        }
    }
    let (page_url_text, mut client) = {
        let mut guard = state.borrow_mut();
        guard.fetch_requests = guard.fetch_requests.saturating_add(1);
        let url = guard.url.clone();
        (url, std::mem::replace(
            &mut guard.http,
            HttpClient::new(FetchConfig {
                allow_private_network: true,
                ..Default::default()
            }),
        ))
    };
    let restore = |state: &Rc<RefCell<PageState>>, client: HttpClient| {
        let mut guard = state.borrow_mut();
        guard.http = client;
    };
    let result = (|| -> Result<Value, String> {
        let base = Url::parse(&page_url_text).map_err(|_| err("fetch_failed", "Failed to fetch: invalid page URL"))?;
        let target = Url::parse(raw_url)
            .or_else(|_| base.join(raw_url))
            .map_err(|error| err("fetch_failed", format!("Failed to fetch: invalid URL: {error}")))?;
        if target.scheme() != "http" && target.scheme() != "https" {
            return Err(err("fetch_failed", format!("Failed to fetch: unsupported scheme {}", target.scheme())));
        }
        validate_url(&target, &client.config).map_err(|error| err("fetch_failed", format!("Failed to fetch: {}", error.message)))?;
        let page_origin = origin_of(&base);
        let target_origin = origin_of(&target);
        let same_origin = page_origin == target_origin;
        let credentials_include = credentials == "include";
        let credentials_omit = credentials == "omit";
        let simple_method = matches!(method.as_str(), "GET" | "HEAD" | "POST");
        let simple_headers = extra_headers
            .iter()
            .all(|(name, value)| is_simple_header(&name.to_ascii_lowercase(), value));
        let needs_preflight = !same_origin && (!simple_method || !simple_headers);
        if needs_preflight {
            let mut preflight_headers = vec![("Origin".to_string(), page_origin.clone())];
            preflight_headers.push(("Access-Control-Request-Method".to_string(), method.clone()));
            let requested_names: Vec<String> = extra_headers
                .iter()
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect();
            if !requested_names.is_empty() {
                preflight_headers.push(("Access-Control-Request-Headers".to_string(), requested_names.join(", ")));
            }
            let preflight = client
                .request("OPTIONS", &target.to_string(), &preflight_headers, None, false, false)
                .map_err(|error| err("cors_blocked", format!("CORS preflight failed: {}", error.message)))?;
            if !(200..300).contains(&preflight.status) {
                return Err(err("cors_blocked", format!("CORS preflight returned status {}", preflight.status)));
            }
            if !cors_allow_origin(&json!(preflight.headers), &page_origin, credentials_include) {
                return Err(err("cors_blocked", "CORS preflight response does not allow this origin"));
            }
            if credentials_include && header_lower(&json!(preflight.headers), "access-control-allow-credentials").as_deref() != Some("true") {
                return Err(err("cors_blocked", "CORS preflight does not allow credentials"));
            }
            if let Some(allow_methods) = header_lower(&json!(preflight.headers), "access-control-allow-methods") {
                let list = split_header_list(&allow_methods);
                if !list.iter().any(|item| item == "*" || item == &method.to_ascii_lowercase()) {
                    return Err(err("cors_blocked", format!("CORS preflight does not allow method {method}")));
                }
            } else if method != "GET" && method != "HEAD" && method != "POST" {
                return Err(err("cors_blocked", "CORS preflight missing Access-Control-Allow-Methods"));
            }
            if !requested_names.is_empty() {
                let allowed = header_lower(&json!(preflight.headers), "access-control-allow-headers")
                    .map(|value| split_header_list(&value))
                    .unwrap_or_default();
                for name in &requested_names {
                    if !allowed.iter().any(|item| item == "*" || item == name) {
                        return Err(err("cors_blocked", format!("CORS preflight does not allow header {name}")));
                    }
                }
            }
        }
        if !same_origin && !extra_headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("origin")) {
            extra_headers.push(("Origin".to_string(), page_origin.clone()));
        }
        if body.is_some() && !extra_headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type")) {
            extra_headers.push(("Content-Type".to_string(), "text/plain;charset=UTF-8".to_string()));
        }
        let send_cookies = !credentials_omit && (same_origin || credentials_include);
        let store_cookies = same_origin && !credentials_omit;
        let response = client
            .request(
                &method,
                &target.to_string(),
                &extra_headers,
                body.as_deref().map(str::as_bytes),
                send_cookies,
                store_cookies,
            )
            .map_err(|error| err("fetch_failed", format!("Failed to fetch: {}: {}", error.code, error.message)))?;
        if !same_origin {
            if !cors_allow_origin(&json!(response.headers), &page_origin, credentials_include) {
                return Err(err("cors_blocked", "CORS response does not allow this origin"));
            }
            if credentials_include {
                if header_lower(&json!(response.headers), "access-control-allow-credentials").as_deref() != Some("true") {
                    return Err(err("cors_blocked", "CORS response does not allow credentials"));
                }
                for raw in &response.set_cookies {
                    client.cookies.store_from(&target, &[raw.clone()]);
                }
            }
        }
        let safe_headers = ["cache-control", "content-language", "content-length", "content-type", "expires", "last-modified", "pragma"];
        let exposed: Vec<String> = header_lower(&json!(response.headers), "access-control-expose-headers")
            .map(|value| split_header_list(&value))
            .unwrap_or_default();
        let mut headers = serde_json::Map::new();
        for (name, value) in &response.headers {
            let lower = name.to_ascii_lowercase();
            if same_origin || safe_headers.contains(&lower.as_str()) || exposed.iter().any(|item| item == "*" || item == &lower) {
                headers.insert(lower, json!(value));
            }
        }
        Ok(json!({
            "status": response.status,
            "statusText": "",
            "url": response.url,
            "headers": headers,
            "body": String::from_utf8_lossy(&response.body).to_string(),
        }))
    })();
    restore(state, client);
    result
}

const BOOTSTRAP_JS: &str = r#"
var __lensReadyState = 'loading';
function __bridge(op, payload) {
  var res = JSON.parse(__lensCall(op, JSON.stringify(payload || {})));
  if (!res.ok) {
    var error = new Error(res.message || res.code || ('Bridge error: ' + op));
    error.code = res.code || 'bridge_error';
    throw error;
  }
  return res.value;
}
function __dom(op, payload) {
  payload = payload || {};
  payload.op = op;
  return __bridge('dom', payload);
}
function __lensNow() { return __bridge('now', {}); }
function __console(level, args) {
  var parts = [];
  for (var i = 0; i < args.length; i++) {
    var item = args[i];
    if (typeof item === 'string') parts.push(item);
    else { try { parts.push(JSON.stringify(item)); } catch (e) { parts.push(String(item)); } }
  }
  try { __bridge('console', { level: level, text: parts.join(' ') }); } catch (e) {}
}
var console = {
  log: function () { __console('log', arguments); },
  info: function () { __console('info', arguments); },
  warn: function () { __console('warn', arguments); },
  error: function () { __console('error', arguments); },
  debug: function () { __console('debug', arguments); },
  trace: function () { __console('trace', arguments); }
};

var __timers = [];
var __nextTimerId = 1;
function setTimeout(fn, delay) {
  var id = __nextTimerId++;
  __timers.push({ id: id, fn: fn, args: Array.prototype.slice.call(arguments, 2), due: __lensNow() + (Number(delay) || 0), interval: null });
  return id;
}
function setInterval(fn, delay) {
  var id = __nextTimerId++;
  var ms = Math.max(1, Number(delay) || 0);
  __timers.push({ id: id, fn: fn, args: Array.prototype.slice.call(arguments, 2), due: __lensNow() + ms, interval: ms });
  return id;
}
function clearTimeout(id) { __timers = __timers.filter(function (timer) { return timer.id !== id; }); }
function clearInterval(id) { clearTimeout(id); }
function queueMicrotask(fn) { Promise.resolve().then(fn); }
function requestAnimationFrame(callback) {
  if (typeof callback !== 'function') throw new TypeError('Callback must be a function');
  return setTimeout(function () { callback(__lensNow()); }, 16);
}
function cancelAnimationFrame(id) { clearTimeout(id); }
var __perfOrigin = __lensNow();
var performance = {
  now: function () { return __lensNow(); },
  get timeOrigin() { return __perfOrigin; }
};
function Event(type, init) {
  this.type = String(type);
  this.bubbles = Boolean(init && init.bubbles);
  this.cancelable = Boolean(init && init.cancelable);
  this.composed = Boolean(init && init.composed);
  this.defaultPrevented = false;
  this.propagationStopped = false;
  this.immediatePropagationStopped = false;
  this.target = null;
  this.currentTarget = null;
  this.isTrusted = false;
  this.timeStamp = __lensNow();
}
Event.prototype.preventDefault = function () { if (this.cancelable) this.defaultPrevented = true; };
Event.prototype.stopPropagation = function () { this.propagationStopped = true; };
Event.prototype.stopImmediatePropagation = function () { this.propagationStopped = true; this.immediatePropagationStopped = true; };
Event.prototype.composedPath = function () { return this.target ? [this.target] : []; };
function CustomEvent(type, init) {
  Event.call(this, type, init);
  this.detail = init && ('detail' in init) ? init.detail : null;
}
CustomEvent.prototype = Object.create(Event.prototype);
CustomEvent.prototype.constructor = CustomEvent;
function __urlEncode(value) {
  return encodeURIComponent(String(value)).replace(/%20/g, '+').replace(/[!'()*]/g, function (ch) {
    return '%' + ch.charCodeAt(0).toString(16).toUpperCase();
  });
}
function __urlDecode(value) {
  try { return decodeURIComponent(String(value).replace(/\+/g, ' ')); } catch (error) { return String(value); }
}
function URLSearchParams(init) {
  this._pairs = [];
  if (init === undefined || init === null) return;
  if (typeof init === 'string') {
    var text = init.charAt(0) === '?' ? init.slice(1) : init;
    if (!text) return;
    var parts = text.split('&');
    for (var i = 0; i < parts.length; i++) {
      var part = parts[i];
      if (!part) continue;
      var index = part.indexOf('=');
      var key = index >= 0 ? part.slice(0, index) : part;
      var value = index >= 0 ? part.slice(index + 1) : '';
      this._pairs.push([__urlDecode(key), __urlDecode(value)]);
    }
    return;
  }
  if (init instanceof URLSearchParams) {
    for (var j = 0; j < init._pairs.length; j++) this._pairs.push([init._pairs[j][0], init._pairs[j][1]]);
    return;
  }
  if (typeof init === 'object') {
    if (typeof init.length === 'number' && typeof init !== 'function') {
      for (var k = 0; k < init.length; k++) {
        if (init[k] && init[k].length >= 2) this._pairs.push([String(init[k][0]), String(init[k][1])]);
      }
    } else {
      var keys = Object.keys(init);
      for (var m = 0; m < keys.length; m++) this._pairs.push([keys[m], String(init[keys[m]])]);
    }
  }
}
URLSearchParams.prototype.append = function (name, value) { this._pairs.push([String(name), String(value)]); };
URLSearchParams.prototype.delete = function (name) { var target = String(name); this._pairs = this._pairs.filter(function (pair) { return pair[0] !== target; }); };
URLSearchParams.prototype.get = function (name) { var target = String(name); for (var i = 0; i < this._pairs.length; i++) if (this._pairs[i][0] === target) return this._pairs[i][1]; return null; };
URLSearchParams.prototype.getAll = function (name) { var target = String(name); var out = []; for (var i = 0; i < this._pairs.length; i++) if (this._pairs[i][0] === target) out.push(this._pairs[i][1]); return out; };
URLSearchParams.prototype.has = function (name) { return this.get(name) !== null; };
URLSearchParams.prototype.set = function (name, value) {
  var target = String(name);
  var replaced = false;
  var next = [];
  for (var i = 0; i < this._pairs.length; i++) {
    if (this._pairs[i][0] === target) {
      if (!replaced) { next.push([target, String(value)]); replaced = true; }
    } else {
      next.push(this._pairs[i]);
    }
  }
  if (!replaced) next.push([target, String(value)]);
  this._pairs = next;
};
URLSearchParams.prototype.sort = function () {
  this._pairs.sort(function (a, b) { return a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0; });
};
URLSearchParams.prototype.toString = function () {
  var parts = [];
  for (var i = 0; i < this._pairs.length; i++) parts.push(__urlEncode(this._pairs[i][0]) + '=' + __urlEncode(this._pairs[i][1]));
  return parts.join('&');
};
URLSearchParams.prototype.entries = function () {
  var pairs = this._pairs.slice();
  var index = 0;
  var iterator = { next: function () { if (index >= pairs.length) return { value: undefined, done: true }; var current = index++; return { value: [pairs[current][0], pairs[current][1]], done: false }; } };
  iterator[Symbol.iterator] = function () { return this; };
  return iterator;
};
URLSearchParams.prototype.keys = function () {
  var iterator = this.entries();
  var original = iterator.next;
  iterator.next = function () { var item = original.call(this); if (!item.done) item.value = item.value[0]; return item; };
  return iterator;
};
URLSearchParams.prototype.values = function () {
  var iterator = this.entries();
  var original = iterator.next;
  iterator.next = function () { var item = original.call(this); if (!item.done) item.value = item.value[1]; return item; };
  return iterator;
};
URLSearchParams.prototype.forEach = function (callback, thisArg) {
  for (var i = 0; i < this._pairs.length; i++) callback.call(thisArg, this._pairs[i][1], this._pairs[i][0], this);
};
URLSearchParams.prototype[Symbol.iterator] = URLSearchParams.prototype.entries;
Object.defineProperty(URLSearchParams.prototype, 'size', { get: function () { return this._pairs.length; } });
function URL(input, base) {
  var data;
  try {
    data = __bridge('urlResolve', { input: String(input), base: base === undefined ? '' : String(base) });
  } catch (error) {
    throw new TypeError('Invalid URL: ' + String(input));
  }
  this._set(data);
}
URL.prototype._set = function (data) {
  this.href = data.href;
  this.origin = data.origin;
  this.protocol = data.protocol;
  this.username = data.username || '';
  this.password = data.password || '';
  this.host = data.host;
  this.hostname = data.hostname;
  this.port = data.port;
  this.pathname = data.pathname;
  this.search = data.search;
  this.hash = data.hash;
  this.searchParams = new URLSearchParams(data.search ? data.search.slice(1) : '');
};
URL.prototype.toString = function () { return this.href; };
URL.prototype.toJSON = function () { return this.href; };
function __lensNextTimerDue() {
  if (!__timers.length) return -1;
  var min = Infinity;
  for (var i = 0; i < __timers.length; i++) if (__timers[i].due < min) min = __timers[i].due;
  return min;
}
function __lensRunDueTimers(now) {
  var due = __timers.filter(function (timer) { return timer.due <= now; });
  var count = 0;
  for (var i = 0; i < due.length; i++) {
    var timer = due[i];
    if (timer.interval !== null) timer.due = now + timer.interval;
    else __timers = __timers.filter(function (item) { return item.id !== timer.id; });
    try {
      if (typeof timer.fn === 'function') timer.fn.apply(globalThis, timer.args);
      else if (typeof timer.fn === 'string') eval(timer.fn);
    } catch (e) {
      console.error(e && e.stack ? e.stack : String(e));
    }
    count++;
  }
  return count;
}

// ---- DOM wrappers ----
var __wrapperCache = new Map();
function __clearWrappers() { __wrapperCache = new Map(); }
function __wrap(epoch, id) {
  if (id === null || id === undefined) return null;
  var key = epoch + ':' + id;
  var cached = __wrapperCache.get(key);
  if (cached) return cached;
  var wrapper = new NodeWrapper(epoch, id);
  __wrapperCache.set(key, wrapper);
  return wrapper;
}
function NodeWrapper(epoch, id) { this._epoch = epoch; this._id = id; }
NodeWrapper.prototype._p = function (extra) {
  var payload = { epoch: this._epoch, node: this._id };
  if (extra) for (var key in extra) payload[key] = extra[key];
  return payload;
};
NodeWrapper.prototype._get = function (name) { return __dom('getProperty', this._p({ name: name })); };
NodeWrapper.prototype._set = function (name, value) { __dom('setProperty', this._p({ name: name, value: value })); };
Object.defineProperties(NodeWrapper.prototype, {
  nodeType: { get: function () { return __dom('nodeType', this._p()); } },
  tagName: { get: function () { return __dom('tagName', this._p()) || ''; } },
  nodeName: { get: function () { return __dom('tagName', this._p()) || '#text'; } },
  textContent: {
    get: function () { return __dom('getProperty', this._p({ name: 'textContent' })); },
    set: function (value) { __dom('setProperty', this._p({ name: 'textContent', value: value == null ? '' : String(value) })); }
  },
  innerText: {
    get: function () { return __dom('getProperty', this._p({ name: 'textContent' })); },
    set: function (value) { __dom('setProperty', this._p({ name: 'textContent', value: value == null ? '' : String(value) })); }
  },
  innerHTML: {
    get: function () { return __dom('getProperty', this._p({ name: 'innerHTML' })); },
    set: function (value) { __dom('setProperty', this._p({ name: 'innerHTML', value: value == null ? '' : String(value) })); }
  },
  outerHTML: { get: function () { return __dom('getProperty', this._p({ name: 'outerHTML' })); } },
  id: { get: function () { return this._get('id'); }, set: function (value) { this._set('id', String(value)); } },
  className: { get: function () { return this._get('className'); }, set: function (value) { this._set('className', String(value)); } },
  value: { get: function () { return this._get('value'); }, set: function (value) { this._set('value', value == null ? '' : String(value)); } },
  checked: { get: function () { return Boolean(this._get('checked')); }, set: function (value) { this._set('checked', Boolean(value)); } },
  disabled: { get: function () { return Boolean(this._get('disabled')); }, set: function (value) { this._set('disabled', Boolean(value)); } },
  hidden: { get: function () { return Boolean(this._get('hidden')); }, set: function (value) { this._set('hidden', Boolean(value)); } },
  type: { get: function () { return this._get('type'); }, set: function (value) { this._set('type', String(value)); } },
  name: { get: function () { return this._get('name'); }, set: function (value) { this._set('name', String(value)); } },
  placeholder: { get: function () { return this._get('placeholder'); }, set: function (value) { this._set('placeholder', String(value)); } },
  href: { get: function () { return this._get('href'); }, set: function (value) { this._set('href', String(value)); } },
  src: { get: function () { return this._get('src'); }, set: function (value) { this._set('src', String(value)); } },
  title: { get: function () { return this._get('title'); }, set: function (value) { this._set('title', String(value)); } },
  alt: { get: function () { return this._get('alt'); }, set: function (value) { this._set('alt', String(value)); } },
  children: { get: function () { return __dom('children', this._p()).map(function (id) { return __wrap(this._epoch, id); }, this); } },
  childNodes: { get: function () { return __dom('childNodes', this._p()).map(function (id) { return __wrap(this._epoch, id); }, this); } },
  firstChild: { get: function () { return __wrap(this._epoch, __dom('firstChild', this._p())); } },
  lastChild: { get: function () { return __wrap(this._epoch, __dom('lastChild', this._p())); } },
  firstElementChild: { get: function () { var list = __dom('children', this._p()); return list.length ? __wrap(this._epoch, list[0]) : null; } },
  lastElementChild: { get: function () { var list = __dom('children', this._p()); return list.length ? __wrap(this._epoch, list[list.length - 1]) : null; } },
  parentNode: { get: function () { return __wrap(this._epoch, __dom('parentNode', this._p())); } },
  parentElement: { get: function () { return __wrap(this._epoch, __dom('parentElement', this._p())); } },
  nextSibling: { get: function () { return __wrap(this._epoch, __dom('nextSibling', this._p())); } },
  previousSibling: { get: function () { return __wrap(this._epoch, __dom('previousSibling', this._p())); } },
  nextElementSibling: {
    get: function () {
      var node = this.nextSibling;
      while (node && node.nodeType !== 1) node = node.nextSibling;
      return node;
    }
  },
  previousElementSibling: {
    get: function () {
      var node = this.previousSibling;
      while (node && node.nodeType !== 1) node = node.previousSibling;
      return node;
    }
  },
  offsetWidth: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.offsetWidth : 0; } },
  offsetHeight: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.offsetHeight : 0; } },
  offsetLeft: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.offsetLeft : 0; } },
  offsetTop: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.offsetTop : 0; } },
  clientWidth: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.clientWidth : 0; } },
  clientHeight: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.clientHeight : 0; } },
  scrollWidth: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.scrollWidth : 0; } },
  scrollHeight: { get: function () { var box = __dom('layoutBox', this._p()); return box ? box.scrollHeight : 0; } },
  ownerDocument: { get: function () { return document; } },
  style: { get: function () { if (!this._styleProxy) this._styleProxy = __styleProxy(this); return this._styleProxy; } },
  classList: { get: function () { return __classList(this); } }
});
NodeWrapper.prototype.getAttribute = function (name) { return __dom('getAttribute', this._p({ name: String(name) })); };
NodeWrapper.prototype.setAttribute = function (name, value) { __dom('setAttribute', this._p({ name: String(name), value: String(value) })); };
NodeWrapper.prototype.removeAttribute = function (name) { __dom('removeAttribute', this._p({ name: String(name) })); };
NodeWrapper.prototype.hasAttribute = function (name) { return Boolean(__dom('hasAttribute', this._p({ name: String(name) }))); };
NodeWrapper.prototype._checkSame = function (other) {
  if (!other || other._id === undefined) throw new TypeError('Expected a Node');
  if (other._epoch !== this._epoch) throw new Error('WrongDocumentError: node belongs to a different document');
  return other;
};
NodeWrapper.prototype.appendChild = function (child) {
  this._checkSame(child);
  __dom('appendChild', { epoch: this._epoch, parent: this._id, child: child._id });
  return child;
};
NodeWrapper.prototype.append = function () {
  for (var i = 0; i < arguments.length; i++) {
    var item = arguments[i];
    var node = (item && item._id !== undefined) ? item : document.createTextNode(String(item));
    this.appendChild(node);
  }
};
NodeWrapper.prototype.insertBefore = function (newNode, reference) {
  this._checkSame(newNode);
  if (reference === null || reference === undefined) { __dom('appendChild', { epoch: this._epoch, parent: this._id, child: newNode._id }); return newNode; }
  this._checkSame(reference);
  __dom('insertBefore', { epoch: this._epoch, parent: this._id, node: newNode._id, reference: reference._id });
  return newNode;
};
NodeWrapper.prototype.removeChild = function (child) {
  this._checkSame(child);
  __dom('removeChild', { epoch: this._epoch, parent: this._id, child: child._id });
  return child;
};
NodeWrapper.prototype.remove = function () { __dom('remove', this._p()); };
NodeWrapper.prototype.contains = function (other) {
  var node = other;
  while (node) { if (node._id === this._id && node._epoch === this._epoch) return true; node = node.parentNode; }
  return false;
};
NodeWrapper.prototype.querySelector = function (selector) {
  var id = __dom('querySelector', this._p({ selector: String(selector), root: this._id }));
  return id === null ? null : __wrap(this._epoch, id);
};
NodeWrapper.prototype.querySelectorAll = function (selector) {
  return __dom('querySelectorAll', this._p({ selector: String(selector), root: this._id })).map(function (id) { return __wrap(this._epoch, id); }, this);
};
NodeWrapper.prototype.getElementsByTagName = function (tag) { return this.querySelectorAll(String(tag)); };
NodeWrapper.prototype.getElementsByClassName = function (names) {
  var parts = String(names).split(/\s+/).filter(Boolean).map(function (name) { return '.' + name; });
  return parts.length ? this.querySelectorAll(parts.join('')) : [];
};
NodeWrapper.prototype.addEventListener = function (type, fn, options) { if (typeof fn === 'function') __addListener(this._id, String(type), fn, options); };
NodeWrapper.prototype.removeEventListener = function (type, fn) { __removeListener(this._id, String(type), fn); };
NodeWrapper.prototype.dispatchEvent = function (event) {
  if (!event || !event.type) return true;
  event.target = this;
  return __dispatchEventOn(this._epoch, this._id, event);
};
NodeWrapper.prototype.click = function () { this.dispatchEvent(__makeEvent('click')); };
NodeWrapper.prototype.focus = function () { if (document) document._activeElement = this; };
NodeWrapper.prototype.blur = function () { if (document && document._activeElement === this) document._activeElement = null; };
NodeWrapper.prototype.matches = function (selector) {
  return Boolean(__dom('matches', this._p({ selector: String(selector) })));
};
NodeWrapper.prototype.closest = function (selector) {
  var id = __dom('closest', this._p({ selector: String(selector) }));
  return id === null ? null : __wrap(this._epoch, id);
};
NodeWrapper.prototype.getBoundingClientRect = function () {
  var box = __dom('layoutBox', this._p());
  if (!box) box = { x: 0, y: 0, width: 0, height: 0 };
  var rect = {
    x: box.x, y: box.y, left: box.x, top: box.y,
    width: box.width, height: box.height,
    right: box.x + box.width, bottom: box.y + box.height
  };
  rect.toJSON = function () {
    return { x: this.x, y: this.y, left: this.left, top: this.top, width: this.width, height: this.height, right: this.right, bottom: this.bottom };
  };
  return rect;
};
NodeWrapper.prototype.scrollIntoView = function () {};

function __styleProxy(el) {
  return new Proxy({}, {
    get: function (target, prop) {
      if (typeof prop === 'symbol') return undefined;
      if (prop === 'setProperty') return function (name, value) { __dom('styleSet', { epoch: el._epoch, node: el._id, name: String(name), value: String(value) }); };
      if (prop === 'getPropertyValue') return function (name) { return __dom('styleGet', { epoch: el._epoch, node: el._id, name: String(name) }); };
      if (prop === 'removeProperty') return function (name) { var old = __dom('styleGet', { epoch: el._epoch, node: el._id, name: String(name) }); __dom('styleSet', { epoch: el._epoch, node: el._id, name: String(name), value: '' }); return old; };
      if (prop === 'cssText') return el.getAttribute('style') || '';
      var kebab = String(prop).replace(/[A-Z]/g, function (ch) { return '-' + ch.toLowerCase(); });
      return __dom('styleGet', { epoch: el._epoch, node: el._id, name: kebab });
    },
    set: function (target, prop, value) {
      if (typeof prop === 'symbol') return true;
      if (prop === 'cssText') { el.setAttribute('style', String(value)); return true; }
      var kebab = String(prop).replace(/[A-Z]/g, function (ch) { return '-' + ch.toLowerCase(); });
      __dom('styleSet', { epoch: el._epoch, node: el._id, name: kebab, value: value == null ? '' : String(value) });
      return true;
    }
  });
}
function __classList(el) {
  var read = function () { return String(el.className || '').split(/\s+/).filter(Boolean); };
  var write = function (list) { el.className = list.join(' '); };
  return {
    add: function () { var list = read(); for (var i = 0; i < arguments.length; i++) if (list.indexOf(arguments[i]) < 0) list.push(arguments[i]); write(list); },
    remove: function () { var list = read().filter(function (name) { return Array.prototype.indexOf.call(arguments, name) < 0; }, arguments); write(list); },
    contains: function (name) { return read().indexOf(name) >= 0; },
    toggle: function (name, force) { var list = read(); var has = list.indexOf(name) >= 0; var should = force === undefined ? !has : Boolean(force); if (should && !has) list.push(name); if (!should && has) list = list.filter(function (x) { return x !== name; }); write(list); return should; },
    toString: function () { return el.className || ''; }
  };
}

// ---- Events ----
var __listeners = new Map();
function __listenerKey(key, type) { return String(key) + '|' + String(type); }
function __addListener(key, type, fn, options) {
  var k = __listenerKey(key, type);
  var list = __listeners.get(k) || [];
  list.push({ fn: fn, once: Boolean(options && options.once) });
  __listeners.set(k, list);
}
function __removeListener(key, type, fn) {
  var k = __listenerKey(key, type);
  var list = __listeners.get(k) || [];
  __listeners.set(k, list.filter(function (item) { return item.fn !== fn; }));
}
function __makeEvent(type) {
  var event = new Event(type, { cancelable: true });
  event.defaultPrevented = false;
  return event;
}
function __invokeListeners(key, event) {
  var k = __listenerKey(key, event.type);
  var list = (__listeners.get(k) || []).slice();
  for (var i = 0; i < list.length; i++) {
    var item = list[i];
    if (item.once) __removeListener(key, event.type, item.fn);
    try { item.fn.call(event.currentTarget || globalThis, event); } catch (e) { console.error(e && e.stack ? e.stack : String(e)); }
    if (event.propagationStopped) break;
  }
}
function __dispatchEventOn(epoch, nodeId, event) {
  var target = __wrap(epoch, nodeId);
  if (!target) return true;
  event.target = target;
  var current = nodeId;
  while (current !== null && current !== undefined) {
    event.currentTarget = __wrap(epoch, current);
    if (current === nodeId) {
      var inline = null;
      try { inline = event.currentTarget.getAttribute('on' + event.type); } catch (e) {}
      if (inline) {
        try { var fn = new Function('event', inline); fn.call(event.currentTarget, event); } catch (e) { console.error(e && e.stack ? e.stack : String(e)); }
      }
    }
    __invokeListeners(current, event);
    if (event.propagationStopped) break;
    current = __dom('parentNode', { epoch: epoch, node: current });
  }
  if (!event.propagationStopped) {
    event.currentTarget = document;
    __invokeListeners('document', event);
  }
  if (!event.propagationStopped) {
    event.currentTarget = window;
    __invokeListeners('window', event);
  }
  return !event.defaultPrevented;
}

// ---- Document ----
function DocumentWrapper(epoch) { this._epoch = epoch; this._writeBuffer = null; this._activeElement = null; }
DocumentWrapper.prototype._p = function (extra) {
  var payload = { epoch: this._epoch };
  if (extra) for (var key in extra) payload[key] = extra[key];
  return payload;
};
Object.defineProperties(DocumentWrapper.prototype, {
  body: { get: function () { var id = __dom('body', this._p()); return id === null ? null : __wrap(this._epoch, id); } },
  head: { get: function () { var id = __dom('head', this._p()); return id === null ? null : __wrap(this._epoch, id); } },
  documentElement: { get: function () { var id = __dom('documentElement', this._p()); return id === null ? null : __wrap(this._epoch, id); } },
  title: { get: function () { return __dom('getTitle', this._p()); }, set: function (value) { __dom('setTitle', this._p({ title: String(value) })); } },
  cookie: { get: function () { return __bridge('cookieGet', {}); }, set: function (value) { __bridge('cookieSet', { value: String(value) }); } },
  readyState: { get: function () { return __lensReadyState; } },
  location: { get: function () { return location; } },
  URL: { get: function () { return location.href; } },
  origin: { get: function () { return location.origin; } },
  defaultView: { get: function () { return window; } },
  activeElement: { get: function () { return this._activeElement; } }
});
DocumentWrapper.prototype.getElementById = function (id) {
  var nodeId = __dom('getById', this._p({ id: String(id) }));
  return nodeId === null ? null : __wrap(this._epoch, nodeId);
};
DocumentWrapper.prototype.querySelector = function (selector) {
  var id = __dom('querySelector', this._p({ selector: String(selector) }));
  return id === null ? null : __wrap(this._epoch, id);
};
DocumentWrapper.prototype.querySelectorAll = function (selector) {
  return __dom('querySelectorAll', this._p({ selector: String(selector) })).map(function (id) { return __wrap(this._epoch, id); }, this);
};
DocumentWrapper.prototype.getElementsByTagName = function (tag) { return this.querySelectorAll(String(tag)); };
DocumentWrapper.prototype.getElementsByClassName = function (names) {
  var parts = String(names).split(/\s+/).filter(Boolean).map(function (name) { return '.' + name; });
  return parts.length ? this.querySelectorAll(parts.join('')) : [];
};
DocumentWrapper.prototype.createElement = function (tag) { return __wrap(this._epoch, __dom('createElement', this._p({ tag: String(tag) }))); };
DocumentWrapper.prototype.elementFromPoint = function (x, y) {
  var id = __dom('elementFromPoint', this._p({ x: Number(x), y: Number(y) }));
  return id === null ? null : __wrap(this._epoch, id);
};
DocumentWrapper.prototype.elementsFromPoint = function (x, y) {
  var element = this.elementFromPoint(x, y);
  return element ? [element] : [];
};
DocumentWrapper.prototype.createTextNode = function (text) { return __wrap(this._epoch, __dom('createTextNode', this._p({ text: String(text) }))); };
DocumentWrapper.prototype.createComment = function (text) { return __wrap(this._epoch, __dom('createComment', this._p({ text: String(text) }))); };
DocumentWrapper.prototype.addEventListener = function (type, fn, options) { if (typeof fn === 'function') __addListener('document', String(type), fn, options); };
DocumentWrapper.prototype.removeEventListener = function (type, fn) { __removeListener('document', String(type), fn); };
DocumentWrapper.prototype.dispatchEvent = function (event) {
  if (!event || !event.type) return true;
  event.target = this;
  event.currentTarget = this;
  __invokeListeners('document', event);
  if (!event.propagationStopped) __invokeListeners('window', event);
  return !event.defaultPrevented;
};
DocumentWrapper.prototype.open = function () {
  this._writeBuffer = '';
  this._epoch = __dom('clearDocument', this._p());
  __clearWrappers();
};
DocumentWrapper.prototype.write = function () {
  if (this._writeBuffer === null) this._writeBuffer = '';
  for (var i = 0; i < arguments.length; i++) this._writeBuffer += String(arguments[i]);
};
DocumentWrapper.prototype.writeln = function () { this.write(Array.prototype.join.call(arguments, '') + '\n'); };
DocumentWrapper.prototype.close = function () {
  if (this._writeBuffer === null) return;
  var html = this._writeBuffer;
  this._writeBuffer = null;
  this._epoch = __dom('loadDocument', this._p({ html: html }));
  __clearWrappers();
};

// ---- Location, navigator, storages ----
var __loc = __bridge('location', {});
var location = {
  get href() { return __loc.href; },
  get origin() { return __loc.origin; },
  get protocol() { return __loc.protocol; },
  get host() { return __loc.host; },
  get hostname() { return __loc.hostname; },
  get port() { return __loc.port; },
  get pathname() { return __loc.pathname; },
  get search() { return __loc.search; },
  get hash() { return __loc.hash; },
  toString: function () { return __loc.href; }
};
var history = {
  length: 1,
  state: null,
  pushState: function (state, title, url) {
    if (url !== undefined && url !== null) {
      __bridge('historyPush', { url: String(url) });
      __loc = __bridge('location', {});
    }
    this.state = state === undefined ? null : state;
    this.length += 1;
  },
  replaceState: function (state, title, url) {
    if (url !== undefined && url !== null) {
      __bridge('historyPush', { url: String(url) });
      __loc = __bridge('location', {});
    }
    this.state = state === undefined ? null : state;
  },
  back: function () {},
  forward: function () {},
  go: function () {}
};
var navigator = { userAgent: 'ChromatinLite/0.1', language: 'en-US', languages: ['en-US'], onLine: true, cookieEnabled: true };
var __epoch = __dom('epoch', {});
var document = new DocumentWrapper(__epoch);
var window = globalThis;
var self = globalThis;
window.window = window;
window.self = window;
window.document = document;
window.location = location;
window.navigator = navigator;
window.console = console;
window.addEventListener = function (type, fn, options) { if (typeof fn === 'function') __addListener('window', String(type), fn, options); };
window.requestAnimationFrame = requestAnimationFrame;
window.cancelAnimationFrame = cancelAnimationFrame;
window.Event = Event;
window.CustomEvent = CustomEvent;
window.URL = URL;
window.URLSearchParams = URLSearchParams;
window.performance = performance;
window.history = history;
window.innerWidth = 800;
window.innerHeight = 600;
window.outerWidth = 800;
window.outerHeight = 600;
window.devicePixelRatio = 1;
window.removeEventListener = function (type, fn) { __removeListener('window', String(type), fn); };
window.dispatchEvent = function (event) {
  if (!event || !event.type) return true;
  event.target = window;
  event.currentTarget = window;
  __invokeListeners('window', event);
  return !event.defaultPrevented;
};

function __lensSetReadyState(state) { __lensReadyState = state; }
function __lensFireDocumentEvent(type) {
  var event = __makeEvent(type);
  event.target = type === 'load' ? window : document;
  event.currentTarget = event.target;
  var handler = window['on' + type];
  if (typeof handler === 'function') { try { handler.call(window, event); } catch (e) { console.error(e && e.stack ? e.stack : String(e)); } }
  __invokeListeners(type === 'load' ? 'window' : 'document', event);
  if (!event.propagationStopped) __invokeListeners(type === 'load' ? 'document' : 'window', event);
}
function __lensFlushMicrotasks() { Promise.resolve().then(function () {}); return 0; }
function __lensDispatchEvent(nodeId, type) { return __dispatchEventOn(document._epoch, nodeId, __makeEvent(type || 'click')); }

function __makeStorage(kind) {
  var api = {
    getItem: function (key) { var value = __bridge('storageGet', { kind: kind, key: String(key) }); return value === null ? null : String(value); },
    setItem: function (key, value) { __bridge('storageSet', { kind: kind, key: String(key), value: String(value) }); },
    removeItem: function (key) { __bridge('storageRemove', { kind: kind, key: String(key) }); },
    clear: function () { __bridge('storageClear', { kind: kind }); },
    key: function (index) { var keys = __bridge('storageKeys', { kind: kind }); return index >= 0 && index < keys.length ? keys[index] : null; }
  };
  return new Proxy(api, {
    get: function (target, prop) {
      if (prop === 'length') return __bridge('storageKeys', { kind: kind }).length;
      if (typeof prop === 'string' && !(prop in target)) {
        var value = __bridge('storageGet', { kind: kind, key: prop });
        return value === null ? undefined : String(value);
      }
      return target[prop];
    },
    set: function (target, prop, value) {
      if (typeof prop === 'string' && !(prop in target) && prop !== 'length') { __bridge('storageSet', { kind: kind, key: prop, value: String(value) }); return true; }
      target[prop] = value; return true;
    },
    deleteProperty: function (target, prop) { if (typeof prop === 'string') __bridge('storageRemove', { kind: kind, key: prop }); return true; }
  });
}
var localStorage = __makeStorage('local');
var sessionStorage = __makeStorage('session');
window.localStorage = localStorage;
window.sessionStorage = sessionStorage;

window.getComputedStyle = function (el) {
  if (!el || el._id === undefined) throw new TypeError('getComputedStyle requires an Element');
  var style = __dom('computedStyle', { epoch: el._epoch, node: el._id });
  return {
    display: style.display || '', visibility: style.visibility || '', color: style.color || '',
    backgroundColor: style.backgroundColor || '', width: style.width || 'auto', height: style.height || 'auto',
    fontSize: style.fontSize || '', position: style.position || '', borderWidth: style.borderWidth || '0px',
    getPropertyValue: function (name) {
      var key = String(name).replace(/-([a-z])/g, function (_, ch) { return ch.toUpperCase(); });
      return style[key] !== undefined ? style[key] : '';
    }
  };
};

function FormData(form) {
  this._entries = [];
  if (form && typeof form.querySelectorAll === 'function') {
    var controls = form.querySelectorAll('input, select, textarea');
    for (var i = 0; i < controls.length; i++) {
      var el = controls[i];
      var name = el.getAttribute('name');
      if (!name) continue;
      if (el.disabled || el.hasAttribute('disabled')) continue;
      var tag = String(el.tagName || '').toLowerCase();
      if (tag === 'input') {
        var type = String(el.getAttribute('type') || 'text').toLowerCase();
        if (type === 'checkbox' || type === 'radio') {
          if (!el.checked) continue;
          var checkedValue = el.getAttribute('value');
          this.append(name, checkedValue === null ? 'on' : checkedValue);
        } else if (type === 'submit' || type === 'button' || type === 'reset' || type === 'file') {
          continue;
        } else {
          this.append(name, el.value);
        }
      } else if (tag === 'select') {
        var options = el.querySelectorAll('option');
        if (options.length && el.getAttribute('multiple') !== null) {
          for (var j = 0; j < options.length; j++) if (options[j].selected) this.append(name, options[j].value);
        } else {
          this.append(name, el.value);
        }
      } else {
        this.append(name, el.value);
      }
    }
  }
}
FormData.prototype.append = function (name, value) { this._entries.push([String(name), String(value)]); };
FormData.prototype.set = function (name, value) {
  var target = String(name);
  var next = [];
  var replaced = false;
  for (var i = 0; i < this._entries.length; i++) {
    if (this._entries[i][0] === target) {
      if (!replaced) { next.push([target, String(value)]); replaced = true; }
    } else {
      next.push(this._entries[i]);
    }
  }
  if (!replaced) next.push([target, String(value)]);
  this._entries = next;
};
FormData.prototype.delete = function (name) { var target = String(name); this._entries = this._entries.filter(function (entry) { return entry[0] !== target; }); };
FormData.prototype.get = function (name) { var target = String(name); for (var i = 0; i < this._entries.length; i++) if (this._entries[i][0] === target) return this._entries[i][1]; return null; };
FormData.prototype.getAll = function (name) { var target = String(name); var out = []; for (var i = 0; i < this._entries.length; i++) if (this._entries[i][0] === target) out.push(this._entries[i][1]); return out; };
FormData.prototype.has = function (name) { return this.get(name) !== null; };
FormData.prototype.entries = function () {
  var entries = this._entries.slice();
  var index = 0;
  var iterator = { next: function () { if (index >= entries.length) return { value: undefined, done: true }; var current = index++; return { value: [entries[current][0], entries[current][1]], done: false }; } };
  iterator[Symbol.iterator] = function () { return this; };
  return iterator;
};
FormData.prototype.keys = function () {
  var iterator = this.entries();
  var original = iterator.next;
  iterator.next = function () { var item = original.call(this); if (!item.done) item.value = item.value[0]; return item; };
  return iterator;
};
FormData.prototype.values = function () {
  var iterator = this.entries();
  var original = iterator.next;
  iterator.next = function () { var item = original.call(this); if (!item.done) item.value = item.value[1]; return item; };
  return iterator;
};
FormData.prototype.forEach = function (callback, thisArg) {
  for (var i = 0; i < this._entries.length; i++) callback.call(thisArg, this._entries[i][1], this._entries[i][0], this);
};
FormData.prototype[Symbol.iterator] = FormData.prototype.entries;

function __serializeBody(body, headers) {
  if (body === undefined || body === null) return null;
  var hasContentType = false;
  for (var existing in headers) if (String(existing).toLowerCase() === 'content-type') hasContentType = true;
  if (body instanceof URLSearchParams) {
    if (!hasContentType) headers['Content-Type'] = 'application/x-www-form-urlencoded;charset=UTF-8';
    return body.toString();
  }
  if (body instanceof FormData) {
    var boundary = '----ChromatinFormBoundary' + Math.random().toString(16).slice(2);
    var parts = [];
    for (var i = 0; i < body._entries.length; i++) {
      var name = body._entries[i][0].replace(/"/g, '%22').replace(/\r/g, '%0D').replace(/\n/g, '%0A');
      parts.push('--' + boundary + '\r\nContent-Disposition: form-data; name="' + name + '"\r\n\r\n' + String(body._entries[i][1]) + '\r\n');
    }
    parts.push('--' + boundary + '--\r\n');
    if (!hasContentType) headers['Content-Type'] = 'multipart/form-data; boundary=' + boundary;
    return parts.join('');
  }
  return String(body);
}

// ---- Fetch / XHR ----
function Headers(init) {
  this._map = {};
  if (init) {
    if (init instanceof Headers) { init.forEach(function (value, key) { this.append(key, value); }, this); }
    else if (typeof init.forEach === 'function' && typeof init.get === 'function') { init.forEach(function (value, key) { this.append(key, value); }, this); }
    else if (typeof init === 'object') { for (var key in init) this.append(key, init[key]); }
  }
}
Headers.prototype.append = function (name, value) { var key = String(name).toLowerCase(); this._map[key] = this._map[key] !== undefined ? this._map[key] + ', ' + String(value) : String(value); };
Headers.prototype.set = function (name, value) { this._map[String(name).toLowerCase()] = String(value); };
Headers.prototype.get = function (name) { var key = String(name).toLowerCase(); return this._map[key] !== undefined ? this._map[key] : null; };
Headers.prototype.has = function (name) { return Object.prototype.hasOwnProperty.call(this._map, String(name).toLowerCase()); };
Headers.prototype.delete = function (name) { delete this._map[String(name).toLowerCase()]; };
Headers.prototype.forEach = function (callback, thisArg) { for (var key in this._map) callback.call(thisArg, this._map[key], key, this); };
Headers.prototype.entries = function () { return Object.keys(this._map).map(function (key) { return [key, this._map[key]]; }, this); };

function Response(data) {
  this.status = data.status;
  this.statusText = data.statusText || '';
  this.ok = data.status >= 200 && data.status < 300;
  this.url = data.url || '';
  this._body = data.body || '';
  this._headers = data.headers || {};
  var self = this;
  this.headers = {
    get: function (name) { var value = self._headers[String(name).toLowerCase()]; return value === undefined ? null : String(value); },
    has: function (name) { return self._headers[String(name).toLowerCase()] !== undefined; },
    forEach: function (callback) { for (var key in self._headers) callback(self._headers[key], key, this); }
  };
}
Response.prototype.text = function () { return Promise.resolve(this._body); };
Response.prototype.json = function () {
  var body = this._body;
  return new Promise(function (resolve, reject) { try { resolve(JSON.parse(body)); } catch (e) { reject(e); } });
};

function fetch(input, init) {
  init = init || {};
  var headers = {};
  if (init.headers) {
    if (typeof init.headers.forEach === 'function' && typeof init.headers.get === 'function') {
      init.headers.forEach(function (value, key) { headers[String(key)] = String(value); });
    } else if (typeof init.headers === 'object') {
      for (var key in init.headers) headers[String(key)] = String(init.headers[key]);
    }
  }
  var serializedBody = __serializeBody(init.body, headers);
  var payload = {
    url: String(input && input.url !== undefined ? input.url : input),
    method: String(init.method || 'GET').toUpperCase(),
    headers: headers,
    body: serializedBody,
    credentials: init.credentials || 'same-origin'
  };
  return new Promise(function (resolve, reject) {
    try {
      var data = __bridge('fetch', payload);
      resolve(new Response(data));
    } catch (error) {
      var typeError = new TypeError(error && error.message ? error.message : 'Failed to fetch');
      typeError.code = error && error.code ? error.code : 'fetch_failed';
      reject(typeError);
    }
  });
}
window.fetch = fetch;
window.Headers = Headers;
window.Response = Response;
window.FormData = FormData;

function XMLHttpRequest() {
  this.readyState = 0; this.status = 0; this.statusText = ''; this.responseText = ''; this.response = '';
  this.responseType = ''; this.onreadystatechange = null; this.onload = null; this.onerror = null;
  this._method = 'GET'; this._url = ''; this._async = true; this._headers = {}; this._listeners = {};
  this._responseHeaders = {};
}
XMLHttpRequest.prototype.open = function (method, url, async) {
  this._method = String(method).toUpperCase(); this._url = String(url); this._async = async !== false; this.readyState = 1;
};
XMLHttpRequest.prototype.setRequestHeader = function (name, value) { this._headers[String(name)] = String(value); };
XMLHttpRequest.prototype.getResponseHeader = function (name) { var value = this._responseHeaders[String(name).toLowerCase()]; return value === undefined ? null : String(value); };
XMLHttpRequest.prototype.getAllResponseHeaders = function () { var out = ''; for (var key in this._responseHeaders) out += key + ': ' + this._responseHeaders[key] + '\r\n'; return out; };
XMLHttpRequest.prototype.addEventListener = function (type, fn) { if (typeof fn === 'function') { this._listeners[type] = this._listeners[type] || []; this._listeners[type].push(fn); } };
XMLHttpRequest.prototype._emit = function (type) {
  var event = { type: type, target: this };
  var handler = this['on' + type];
  if (typeof handler === 'function') { try { handler.call(this, event); } catch (e) { console.error(e && e.stack ? e.stack : String(e)); } }
  var list = this._listeners[type] || [];
  for (var i = 0; i < list.length; i++) { try { list[i].call(this, event); } catch (e) { console.error(e && e.stack ? e.stack : String(e)); } }
};
XMLHttpRequest.prototype.send = function (body) {
  var self = this;
  var perform = function () {
    try {
      var xhrHeaders = {};
      for (var headerName in self._headers) xhrHeaders[headerName] = self._headers[headerName];
      var xhrBody = __serializeBody(body, xhrHeaders);
      var data = __bridge('fetch', { url: self._url, method: self._method, headers: xhrHeaders, body: xhrBody, credentials: 'same-origin' });
      self.status = data.status; self.statusText = data.statusText || ''; self.responseText = data.body || '';
      self._responseHeaders = data.headers || {};
      if (self.responseType === 'json') { try { self.response = JSON.parse(self.responseText); } catch (e) { self.response = null; } }
      else self.response = self.responseText;
      self.readyState = 4;
      self._emit('readystatechange');
      self._emit('load');
    } catch (error) {
      self.readyState = 4; self.status = 0;
      self._emit('readystatechange');
      self._emit('error');
    }
  };
  if (this._async) setTimeout(perform, 0); else perform();
};
window.XMLHttpRequest = XMLHttpRequest;
window.Promise = Promise;

function MutationObserver(callback) {
  if (typeof callback !== 'function') throw new TypeError('MutationObserver callback must be a function');
  this._callback = callback;
  this._observations = [];
  this._records = [];
  this._scheduled = false;
}
MutationObserver.prototype.observe = function (target, options) {
  if (!target || target._id === undefined || target._epoch === undefined) throw new TypeError('observe requires a Node');
  options = options || {};
  var wantsChildList = Boolean(options.childList);
  var wantsAttributes = Boolean(options.attributes);
  var wantsCharacterData = Boolean(options.characterData);
  if (!wantsChildList && !wantsAttributes && !wantsCharacterData) {
    throw new TypeError('MutationObserver options must include childList, attributes, or characterData');
  }
  this._observations = this._observations.filter(function (obs) {
    return !(obs.id === target._id && obs.epoch === target._epoch);
  });
  this._observations.push({
    id: target._id,
    epoch: target._epoch,
    childList: wantsChildList,
    attributes: wantsAttributes,
    characterData: wantsCharacterData,
    subtree: Boolean(options.subtree),
    attributeOldValue: Boolean(options.attributeOldValue),
    attributeFilter: options.attributeFilter ? Array.prototype.slice.call(options.attributeFilter).map(function (name) { return String(name).toLowerCase(); }) : null,
    characterDataOldValue: Boolean(options.characterDataOldValue)
  });
  if (__mutationObservers.indexOf(this) < 0) __mutationObservers.push(this);
};
MutationObserver.prototype.disconnect = function () {
  this._observations = [];
  this._records = [];
  var index = __mutationObservers.indexOf(this);
  if (index >= 0) __mutationObservers.splice(index, 1);
};
MutationObserver.prototype.takeRecords = function () {
  var records = this._records.slice();
  this._records = [];
  return records;
};
var __mutationObservers = [];
var __domRaw = __dom;
var __mutationBridgeInstalled = false;
function __mutationSchedule(observer) {
  if (observer._scheduled) return;
  observer._scheduled = true;
  Promise.resolve().then(function () {
    observer._scheduled = false;
    var records = observer._records.slice();
    observer._records = [];
    if (!records.length) return;
    try {
      observer._callback.call(observer, records, observer);
    } catch (error) {
      console.error(error && error.stack ? error.stack : String(error));
    }
  });
}
function __mutationIsDescendant(epoch, ancestorId, nodeId) {
  var current = nodeId;
  while (current !== null && current !== undefined) {
    if (current === ancestorId) return true;
    current = __domRaw('parentNode', { epoch: epoch, node: current });
  }
  return false;
}
function __mutationNotify(epoch, kind, targetId, detail) {
  if (!__mutationObservers.length || targetId === null || targetId === undefined) return;
  for (var i = 0; i < __mutationObservers.length; i++) {
    var observer = __mutationObservers[i];
    if (!observer._observations.length || observer._targetsHandling) continue;
    for (var j = 0; j < observer._observations.length; j++) {
      var obs = observer._observations[j];
      if (obs.epoch !== epoch) continue;
      if (obs.id !== targetId && !(obs.subtree && __mutationIsDescendant(epoch, obs.id, targetId))) continue;
      if (kind === 'childList' && !obs.childList) continue;
      if (kind === 'attributes') {
        if (!obs.attributes) continue;
        var attributeName = String(detail.attributeName || '').toLowerCase();
        if (obs.attributeFilter && obs.attributeFilter.indexOf(attributeName) < 0) continue;
      }
      if (kind === 'characterData' && !obs.characterData) continue;
      var record = {
        type: kind,
        target: __wrap(epoch, targetId),
        addedNodes: [],
        removedNodes: [],
        previousSibling: null,
        nextSibling: null,
        attributeName: kind === 'attributes' ? String(detail.attributeName || '').toLowerCase() : null,
        attributeNamespace: null,
        oldValue: kind === 'attributes' ? (obs.attributeOldValue ? detail.oldValue : null) : (kind === 'characterData' ? (obs.characterDataOldValue ? detail.oldValue : null) : null)
      };
      if (kind === 'childList') {
        if (detail.added) for (var a = 0; a < detail.added.length; a++) record.addedNodes.push(__wrap(epoch, detail.added[a]));
        if (detail.removed) for (var r = 0; r < detail.removed.length; r++) record.removedNodes.push(__wrap(epoch, detail.removed[r]));
      }
      observer._records.push(record);
      __mutationSchedule(observer);
      break;
    }
  }
}
function __mutationIds(values) {
  if (!Array.isArray(values)) return [];
  var ids = [];
  for (var i = 0; i < values.length; i++) ids.push(Number(values[i]));
  return ids;
}
function __mutationDiffChildren(before, after) {
  var beforeIds = __mutationIds(before);
  var afterIds = __mutationIds(after);
  var removed = beforeIds.filter(function (id) { return afterIds.indexOf(id) < 0; });
  var added = afterIds.filter(function (id) { return beforeIds.indexOf(id) < 0; });
  return { removed: removed, added: added };
}
function __installMutationObserverBridge() {
  if (__mutationBridgeInstalled) return;
  __mutationBridgeInstalled = true;
  __dom = function (op, payload) {
    payload = payload || {};
    var epoch = payload.epoch !== undefined ? payload.epoch : (typeof document !== 'undefined' ? document._epoch : 0);
    var watching = __mutationObservers.length > 0;
    var beforeChildren = null;
    var beforeNodeType = null;
    var oldAttribute = null;
    var oldParent = null;
    if (watching) {
      if (op === 'setProperty' && (payload.name === 'textContent' || payload.name === 'innerText' || payload.name === 'innerHTML')) {
        beforeNodeType = __domRaw('nodeType', { epoch: epoch, node: payload.node });
        if (beforeNodeType === 3) {
          oldAttribute = __domRaw('getProperty', { epoch: epoch, node: payload.node, name: 'textContent' });
        } else {
          beforeChildren = __domRaw('childNodes', { epoch: epoch, node: payload.node });
        }
      } else if (op === 'setAttribute' || op === 'removeAttribute') {
        oldAttribute = __domRaw('getAttribute', { epoch: epoch, node: payload.node, name: payload.name });
      } else if (op === 'styleSet') {
        oldAttribute = __domRaw('getAttribute', { epoch: epoch, node: payload.node, name: 'style' });
      } else if (op === 'setProperty' && (payload.name === 'className' || payload.name === 'class' || payload.name === 'id')) {
        oldAttribute = __domRaw('getAttribute', { epoch: epoch, node: payload.node, name: payload.name === 'className' ? 'class' : payload.name });
      } else if (op === 'remove') {
        oldParent = __domRaw('parentNode', { epoch: epoch, node: payload.node });
      }
    }
    var result = __domRaw(op, payload);
    if (watching) {
      if (op === 'setProperty' && (payload.name === 'textContent' || payload.name === 'innerText' || payload.name === 'innerHTML')) {
        if (beforeNodeType === 3) {
          __mutationNotify(epoch, 'characterData', payload.node, { oldValue: oldAttribute });
        } else {
          var afterChildren = __domRaw('childNodes', { epoch: epoch, node: payload.node });
          var diff = __mutationDiffChildren(beforeChildren, afterChildren);
          __mutationNotify(epoch, 'childList', payload.node, { added: diff.added, removed: diff.removed });
        }
      } else if (op === 'setAttribute') {
        __mutationNotify(epoch, 'attributes', payload.node, { attributeName: payload.name, oldValue: oldAttribute });
      } else if (op === 'removeAttribute') {
        __mutationNotify(epoch, 'attributes', payload.node, { attributeName: payload.name, oldValue: oldAttribute });
      } else if (op === 'styleSet') {
        __mutationNotify(epoch, 'attributes', payload.node, { attributeName: 'style', oldValue: oldAttribute });
      } else if (op === 'setProperty' && (payload.name === 'className' || payload.name === 'class' || payload.name === 'id')) {
        __mutationNotify(epoch, 'attributes', payload.node, { attributeName: payload.name === 'className' ? 'class' : payload.name, oldValue: oldAttribute });
      } else if (op === 'appendChild') {
        __mutationNotify(epoch, 'childList', payload.parent, { added: [payload.child], removed: [] });
      } else if (op === 'insertBefore') {
        __mutationNotify(epoch, 'childList', payload.parent, { added: [payload.node], removed: [] });
      } else if (op === 'removeChild') {
        __mutationNotify(epoch, 'childList', payload.parent, { added: [], removed: [payload.child] });
      } else if (op === 'remove' && oldParent !== null && oldParent !== undefined) {
        __mutationNotify(epoch, 'childList', oldParent, { added: [], removed: [payload.node] });
      }
    }
    return result;
  };
}
window.MutationObserver = MutationObserver;
__installMutationObserverBridge();
"#;

#[cfg(test)]
mod module_scanner_tests {
    use super::extract_module_specifiers;

    #[test]
    fn extracts_static_import_and_export_specifiers_only() {
        let source = r#"
            // import "./comment.js";
            const text = "import './string.js'";
            import { a, b as c } from "./lib/a.js";
            import "./side.js";
            export { x } from './reexport.js';
            export * as ns from "./star.js";
            export const local = 1;
            export function fn() { return "from './not-a-module.js'"; }
            import(`./dynamic.js`);
            import defaultExport from './default.js';
        "#;
        let specs = extract_module_specifiers(source);
        assert_eq!(
            specs,
            vec![
                "./lib/a.js",
                "./side.js",
                "./reexport.js",
                "./star.js",
                "./default.js"
            ]
        );
    }
}
