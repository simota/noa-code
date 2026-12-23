use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use boa_engine::builtins::promise::PromiseState;
use boa_engine::module::{ModuleLoader, Referrer};
use boa_engine::object::builtins::{JsPromise, JsUint8Array};
use boa_engine::{
    Context, JsNativeError, JsResult, JsString, JsValue, Module, NativeFunction, Source, js_string,
};
use serde_json::{Value, json};

mod typescript;

const PRELUDE: &str = include_str!("prelude.js");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Prepend,
    User,
    Append,
    Builtin,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prepend => "prepend",
            Self::User => "user",
            Self::Append => "append",
            Self::Builtin => "builtin",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ModSpec {
    pub id: String,
    pub name: String,
    pub tier: Tier,
    pub root: PathBuf,
    pub module: PathBuf,
    pub source: Option<String>,
    pub options: Value,
}

pub trait Host: Send + 'static {
    fn call(&mut self, plugin: &str, method: &str, arguments: Value) -> Result<Value, String>;
    fn debug(&mut self, line: &str);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub id: String,
    pub tier: Tier,
    pub events: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub id: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub loaded: Vec<Loaded>,
    pub failures: Vec<Failure>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub result: Value,
    pub passed: Option<Value>,
}

pub struct Pending {
    reply: Option<mpsc::Receiver<Outcome>>,
    fallback: Outcome,
}

impl Pending {
    pub fn wait_for(self, limit: std::time::Duration) -> Option<Outcome> {
        match self.reply {
            Some(reply) => match reply.recv_timeout(limit) {
                Ok(outcome) => Some(outcome),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => Some(self.fallback),
            },
            None => Some(self.fallback),
        }
    }

    pub fn wait(self) -> Outcome {
        match self.reply {
            Some(reply) => reply.recv().unwrap_or(self.fallback),
            None => self.fallback,
        }
    }
}

struct Request {
    event: String,
    value: Value,
    owner: Option<String>,
    engine: Value,
    reply: mpsc::Sender<Outcome>,
}

pub struct Runtime {
    requests: Option<mpsc::Sender<Request>>,
    events: BTreeSet<String>,
}

impl Runtime {
    pub fn empty() -> Self {
        Self {
            requests: None,
            events: BTreeSet::new(),
        }
    }

    pub fn start(specs: Vec<ModSpec>, host: Box<dyn Host>) -> (Self, Report) {
        if specs.is_empty() {
            return (Self::empty(), Report::default());
        }
        let (requests, inbox) = mpsc::channel();
        let (ready, loaded) = mpsc::channel();
        thread::Builder::new()
            .name("mods".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || worker(specs, host, inbox, ready))
            .expect("spawn the mod worker thread");
        let report = loaded.recv().unwrap_or_default();
        let events = report
            .loaded
            .iter()
            .flat_map(|loaded| loaded.events.iter().cloned())
            .collect();
        (
            Self {
                requests: Some(requests),
                events,
            },
            report,
        )
    }

    pub fn handles(&self, event: &str) -> bool {
        self.events.contains(event)
    }

    pub fn emit(&self, event: &str, value: Value, engine: Value) -> Pending {
        self.send(event, value, None, engine)
    }

    pub fn emit_to(&self, owner: &str, event: &str, value: Value, engine: Value) -> Pending {
        self.send(event, value, Some(owner.to_owned()), engine)
    }

    fn send(&self, event: &str, value: Value, owner: Option<String>, engine: Value) -> Pending {
        let fallback = Outcome {
            result: engine.clone(),
            passed: Some(value.clone()),
        };
        let Some(requests) = self.requests.as_ref().filter(|_| self.handles(event)) else {
            return Pending {
                reply: None,
                fallback,
            };
        };
        let (reply, receiver) = mpsc::channel();
        let sent = requests.send(Request {
            event: event.to_owned(),
            value,
            owner,
            engine,
            reply,
        });
        Pending {
            reply: sent.is_ok().then_some(receiver),
            fallback,
        }
    }
}

thread_local! {
    static HOST: RefCell<Option<Box<dyn Host>>> = RefCell::new(None);
}

fn worker(
    specs: Vec<ModSpec>,
    host: Box<dyn Host>,
    inbox: mpsc::Receiver<Request>,
    ready: mpsc::Sender<Report>,
) {
    HOST.with_borrow_mut(|slot| *slot = Some(host));
    let loader = Rc::new(Loader {
        roots: specs.iter().map(|spec| spec.root.clone()).collect(),
        modules: RefCell::new(HashMap::new()),
    });
    let mut context = match prepare(loader) {
        Ok(context) => context,
        Err(error) => {
            let failures = specs
                .iter()
                .map(|spec| Failure {
                    id: spec.id.clone(),
                    error: error.to_string(),
                })
                .collect();
            let _ = ready.send(Report {
                loaded: Vec::new(),
                failures,
            });
            return;
        }
    };
    let mut report = Report::default();
    for spec in &specs {
        match load(&mut context, spec) {
            Ok(events) => {
                debug(&format!(
                    "hooks module {} loaded (worker, tier {}); events: {}",
                    spec.id,
                    spec.tier.label(),
                    events.join(",")
                ));
                report.loaded.push(Loaded {
                    id: spec.id.clone(),
                    tier: spec.tier,
                    events,
                });
            }
            Err(error) => {
                debug(&format!("hooks module {} failed to load: {error}", spec.id));
                report.failures.push(Failure {
                    id: spec.id.clone(),
                    error,
                });
            }
        }
    }
    if ready.send(report).is_err() {
        return;
    }
    for request in inbox {
        let fallback = Outcome {
            result: request.engine.clone(),
            passed: Some(request.value.clone()),
        };
        let outcome = dispatch(&mut context, &request).unwrap_or_else(|error| {
            debug(&format!("{} dispatch failed: {error}", request.event));
            fallback
        });
        let _ = request.reply.send(outcome);
    }
}

fn debug(line: &str) {
    HOST.with_borrow_mut(|host| {
        if let Some(host) = host {
            host.debug(line);
        }
    });
}

fn prepare(loader: Rc<Loader>) -> JsResult<Context> {
    let mut context = Context::builder().module_loader(loader).build()?;
    context.register_global_callable(js_string!("btoa"), 1, NativeFunction::from_fn_ptr(btoa))?;
    context.register_global_callable(js_string!("__utf8"), 1, NativeFunction::from_fn_ptr(utf8))?;
    context.register_global_callable(
        js_string!("__host"),
        3,
        NativeFunction::from_fn_ptr(host_call),
    )?;
    context.eval(Source::from_bytes(PRELUDE))?;
    Ok(context)
}

fn btoa(_: &JsValue, arguments: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let input = arguments
        .first()
        .ok_or_else(|| JsNativeError::typ().with_message("btoa requires a string"))?
        .to_string(context)?;
    let bytes = input
        .iter()
        .map(u8::try_from)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| JsNativeError::typ().with_message("btoa expects Latin-1 characters"))?;
    Ok(text(&STANDARD.encode(bytes)))
}

fn utf8(_: &JsValue, arguments: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let input = arguments
        .first()
        .cloned()
        .unwrap_or_default()
        .to_string(context)?
        .to_std_string_lossy();
    Ok(JsUint8Array::from_iter(input.bytes(), context)?.into())
}

fn host_call(_: &JsValue, arguments: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let mut text = |index: usize| -> JsResult<String> {
        Ok(arguments
            .get(index)
            .cloned()
            .unwrap_or_default()
            .to_string(context)?
            .to_std_string_escaped())
    };
    let (plugin, method, raw) = (text(0)?, text(1)?, text(2)?);
    let arguments = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let reply = HOST.with_borrow_mut(|host| {
        let host = host.as_mut().expect("the mod worker holds its host");
        if method == "debug" {
            host.debug(arguments["text"].as_str().unwrap_or_default());
            return Ok(Value::Null);
        }
        host.call(&plugin, &method, arguments)
    });
    let reply = match reply {
        Ok(value) => json!({ "value": value }),
        Err(error) => json!({ "error": error }),
    };
    Ok(JsValue::from(JsString::from(reply.to_string().as_str())))
}

fn settle(context: &mut Context, promise: &JsPromise) -> Result<JsValue, String> {
    context.run_jobs().map_err(|error| error.to_string())?;
    match promise.state() {
        PromiseState::Fulfilled(value) => Ok(value),
        PromiseState::Rejected(reason) => Err(describe(context, &reason)),
        PromiseState::Pending => Err("it did not settle".into()),
    }
}

fn describe(context: &mut Context, value: &JsValue) -> String {
    value.to_string(context).map_or_else(
        |error| error.to_string(),
        |text| text.to_std_string_escaped(),
    )
}

fn call_global(
    context: &mut Context,
    name: &str,
    arguments: &[JsValue],
) -> Result<JsValue, String> {
    let function = context
        .global_object()
        .get(JsString::from(name), context)
        .map_err(|error| error.to_string())?;
    let function = function
        .as_callable()
        .ok_or_else(|| format!("{name} is missing from the mod prelude"))?;
    let value = function
        .call(&JsValue::undefined(), arguments, context)
        .map_err(|error| error.to_string())?;
    let promise = value
        .as_object()
        .and_then(|object| JsPromise::from_object(object.clone()).ok())
        .ok_or_else(|| format!("{name} did not return a promise"))?;
    let value = settle(context, &promise)?;
    Ok(value)
}

fn text(value: &str) -> JsValue {
    JsValue::from(JsString::from(value))
}

fn parse_module(
    path: &Path,
    source: Option<&str>,
    context: &mut Context,
) -> Result<Module, String> {
    let file;
    let source = if let Some(source) = source {
        source
    } else {
        file = fs::read_to_string(path).map_err(|error| error.to_string())?;
        &file
    };
    let compiled;
    let code = match path.extension().and_then(|ext| ext.to_str()) {
        Some("ts" | "tsx") => {
            compiled = typescript::transform(path, source)?;
            &compiled
        }
        _ => source,
    };
    Module::parse(
        Source::from_bytes(code.as_bytes()).with_path(path),
        None,
        context,
    )
    .map_err(|error| error.to_string())
}

fn load(context: &mut Context, spec: &ModSpec) -> Result<Vec<String>, String> {
    if !matches!(
        spec.module.extension().and_then(|ext| ext.to_str()),
        Some("js" | "mjs" | "ts" | "tsx")
    ) {
        return Err(format!(
            "{}: expected a .js, .mjs, .ts or .tsx hooks module",
            spec.module.display()
        ));
    }
    let module = parse_module(&spec.module, spec.source.as_deref(), context)
        .map_err(|error| format!("{}: {error}", spec.module.display()))?;
    let promise = module.load_link_evaluate(context);
    settle(context, &promise)?;
    let register = module
        .namespace(context)
        .get(js_string!("register"), context)
        .map_err(|error| error.to_string())?;
    let events = call_global(
        context,
        "__load",
        &[
            text(&spec.id),
            text(&spec.name),
            text(spec.tier.label()),
            register,
            text(&spec.options.to_string()),
        ],
    )?;
    let events = describe(context, &events);
    serde_json::from_str(&events).map_err(|error| error.to_string())
}

fn dispatch(context: &mut Context, request: &Request) -> Result<Outcome, String> {
    let owner = request.owner.as_deref().map_or_else(JsValue::null, text);
    let reply = call_global(
        context,
        "__dispatch",
        &[
            text(&request.event),
            text(&request.value.to_string()),
            owner,
            text(&request.engine.to_string()),
        ],
    )?;
    let reply: Value =
        serde_json::from_str(&describe(context, &reply)).map_err(|error| error.to_string())?;
    Ok(Outcome {
        result: reply["result"].clone(),
        passed: Some(reply["passed"].clone()).filter(|passed| !passed.is_null()),
    })
}

struct Loader {
    roots: Vec<PathBuf>,
    modules: RefCell<HashMap<PathBuf, Module>>,
}

impl Loader {
    fn resolve(&self, referrer: Option<&Path>, specifier: &str) -> Result<PathBuf, String> {
        if matches!(specifier, "claude-code" | "claude-code/jsx-runtime") {
            return Ok(PathBuf::from("claude-code"));
        }
        if !(specifier.starts_with("./") || specifier.starts_with("../")) {
            return Err(format!(
                "cannot import {specifier:?}: a hooks module imports only files inside its plugin, by relative path"
            ));
        }
        let referrer = referrer.ok_or_else(|| format!("cannot import {specifier:?} here"))?;
        let root = self
            .roots
            .iter()
            .filter(|root| referrer.starts_with(root))
            .max_by_key(|root| root.as_os_str().len())
            .ok_or_else(|| format!("cannot import {specifier:?} from a built-in mod"))?;
        let base = referrer.parent().unwrap_or(root);
        let mut path = base.join(specifier);
        if path.extension().is_none()
            && !path.is_file()
            && let Some(found) = ["ts", "tsx", "js", "mjs"]
                .iter()
                .map(|ext| path.with_extension(ext))
                .find(|candidate| candidate.is_file())
        {
            path = found;
        }
        let path = path
            .canonicalize()
            .map_err(|error| format!("cannot import {specifier:?}: {error}"))?;
        let root = root.canonicalize().map_err(|error| error.to_string())?;
        if !path.starts_with(&root) {
            return Err(format!(
                "cannot import {specifier:?}: it is outside the plugin"
            ));
        }
        Ok(path)
    }

    fn module(&self, path: PathBuf, context: &mut Context) -> JsResult<Module> {
        if let Some(module) = self.modules.borrow().get(&path) {
            return Ok(module.clone());
        }
        let source = match path.to_str() {
            Some("claude-code") => Some(include_str!("claude-code.js")),
            _ => None,
        };
        let module = parse_module(&path, source, context).map_err(|error| {
            JsNativeError::typ().with_message(format!("{}: {error}", path.display()))
        })?;
        self.modules.borrow_mut().insert(path, module.clone());
        Ok(module)
    }
}

impl ModuleLoader for Loader {
    fn load_imported_module(
        self: Rc<Self>,
        referrer: Referrer,
        request: boa_engine::module::ModuleRequest,
        context: &RefCell<&mut Context>,
    ) -> impl Future<Output = JsResult<Module>> {
        let specifier = request.specifier().to_std_string_escaped();
        let result = self
            .resolve(referrer.path(), &specifier)
            .map_err(|message| JsNativeError::typ().with_message(message).into())
            .and_then(|path| self.module(path, &mut context.borrow_mut()));
        async { result }
    }
}
