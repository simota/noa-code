mod globals;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, Write as _};

use boa_engine::builtins::promise::{PromiseState, ResolvingFunctions};
use boa_engine::object::builtins::JsPromise;
use boa_engine::property::Attribute;
use boa_engine::{Context, JsError, JsNativeError, JsValue, Source, js_string};
use serde_json::{Value, json};

use super::Reply;
use super::preludes::{CODE_MODE_PRELUDE, WORKFLOW_PRELUDE};
use super::process_limits::limit_address_space;
use globals::new_context;

struct EngineState {
    next_id: u64,
    resolvers: HashMap<u64, ResolvingFunctions>,
    stdout: String,
    stderr: String,
    outbox: VecDeque<Value>,
    in_flight: usize,
    max_in_flight: usize,
}

fn flush_outbox() -> io::Result<()> {
    loop {
        let next = ENGINE.with(|slot| {
            let mut guard = slot.borrow_mut();
            let state = guard.as_mut()?;
            let is_call = state.outbox.front()?.get("call").is_some();
            if is_call && state.in_flight >= state.max_in_flight {
                return None;
            }
            if is_call {
                state.in_flight += 1;
            }
            state.outbox.pop_front()
        });
        match next {
            Some(message) => send_to_parent(&message)?,
            None => return Ok(()),
        }
    }
}

fn queue_for_parent(message: Value) -> io::Result<()> {
    ENGINE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            state.outbox.push_back(message);
        }
    });
    flush_outbox()
}

thread_local! {
    static ENGINE: RefCell<Option<EngineState>> = const { RefCell::new(None) };
}

fn send_to_parent(message: &Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{message}")?;
    out.flush()
}

fn format_js_error(error: &JsError, context: &mut Context) -> String {
    if let Some(opaque) = error.as_opaque()
        && let Ok(text) = opaque.to_string(context)
    {
        return text.to_std_string_escaped();
    }
    error.to_string()
}

fn read_reply(input: &mut impl BufRead) -> Result<Reply, String> {
    let mut line = String::new();
    loop {
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => return Err("JavaScript host bridge disconnected.".into()),
            Ok(_) => {}
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(id) = message["reply"].as_u64() {
            let result = match message.get("error").and_then(Value::as_str) {
                Some(error) => Err(error.to_owned()),
                None => Ok(message["ok"].clone()),
            };
            return Ok((id, result));
        }
    }
}

fn drive_promise(
    context: &mut Context,
    root: JsPromise,
    input: &mut impl BufRead,
) -> Result<Value, String> {
    loop {
        context
            .run_jobs()
            .map_err(|error| format_js_error(&error, context))?;
        match root.state() {
            PromiseState::Fulfilled(value) => {
                return value
                    .to_json(context)
                    .map(|opt| opt.unwrap_or(Value::Null))
                    .map_err(|error| format_js_error(&error, context));
            }
            PromiseState::Rejected(reason) => {
                return Err(reason
                    .to_string(context)
                    .map(|text| text.to_std_string_escaped())
                    .unwrap_or_else(|_| "JavaScript promise rejected".into()));
            }
            PromiseState::Pending => {}
        }
        let has_pending = ENGINE.with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|state| !state.resolvers.is_empty())
        });
        if !has_pending {
            return Err("JavaScript promise did not settle.".into());
        }
        let reply = read_reply(input)?;
        ENGINE.with(|slot| {
            if let Some(state) = slot.borrow_mut().as_mut() {
                state.in_flight = state.in_flight.saturating_sub(1);
            }
        });
        flush_outbox().map_err(|error| format!("JavaScript host bridge failed: {error}"))?;
        settle_host_response(context, reply)?;
    }
}

fn settle_host_response(context: &mut Context, (id, result): Reply) -> Result<(), String> {
    let resolvers = ENGINE.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .and_then(|state| state.resolvers.remove(&id))
    });
    let Some(resolvers) = resolvers else {
        return Ok(());
    };
    match result {
        Ok(value) => {
            let js_value =
                JsValue::from_json(&value, context).map_err(|e| format_js_error(&e, context))?;
            resolvers
                .resolve
                .call(&JsValue::undefined(), &[js_value], context)
                .map_err(|e| format_js_error(&e, context))?;
        }
        Err(message) => {
            let error = JsNativeError::error()
                .with_message(message)
                .into_opaque(context);
            resolvers
                .reject
                .call(&JsValue::undefined(), &[error.into()], context)
                .map_err(|e| format_js_error(&e, context))?;
        }
    }
    Ok(())
}

fn run_worker_script(start: &Value, input: &mut impl BufRead) -> Result<Value, String> {
    let mut context = new_context(start)?;
    if start["mode"] == "workflow" {
        let meta = JsValue::from_json(&start["meta"], &mut context)
            .map_err(|e| format_js_error(&e, &mut context))?;
        context
            .register_global_property(js_string!("meta"), meta, Attribute::READONLY)
            .map_err(|e| format_js_error(&e, &mut context))?;
        let args = match start.get("args").filter(|args| !args.is_null()) {
            Some(value) => JsValue::from_json(value, &mut context)
                .map_err(|e| format_js_error(&e, &mut context))?,
            None => JsValue::undefined(),
        };
        context
            .register_global_property(js_string!("args"), args, Attribute::READONLY)
            .map_err(|e| format_js_error(&e, &mut context))?;
        context
            .eval(Source::from_bytes(WORKFLOW_PRELUDE))
            .map_err(|e| format_js_error(&e, &mut context))?;
    } else {
        context
            .eval(Source::from_bytes(CODE_MODE_PRELUDE))
            .map_err(|e| format_js_error(&e, &mut context))?;
    }
    let source = start["source"].as_str().unwrap_or_default();
    let value = context
        .eval(Source::from_bytes(source))
        .map_err(|e| format_js_error(&e, &mut context))?;
    let promise = value
        .as_object()
        .ok_or_else(|| "JavaScript did not produce a Promise.".to_owned())?
        .clone();
    let root = JsPromise::from_object(promise).map_err(|e| format_js_error(&e, &mut context))?;
    drive_promise(&mut context, root, input)
}

pub(crate) fn worker_main() -> i32 {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = String::new();
    if input.read_line(&mut line).is_err() {
        return 1;
    }
    let Ok(message) = serde_json::from_str::<Value>(&line) else {
        return 1;
    };
    let start = &message["start"];
    if let Some(memory) = start["memory_limit"].as_u64() {
        limit_address_space(memory);
    }
    ENGINE.with(|slot| {
        *slot.borrow_mut() = Some(EngineState {
            next_id: 1,
            resolvers: HashMap::new(),
            stdout: String::new(),
            stderr: String::new(),
            outbox: VecDeque::new(),
            in_flight: 0,
            max_in_flight: start["max_in_flight"]
                .as_u64()
                .and_then(|limit| usize::try_from(limit).ok())
                .unwrap_or(usize::MAX)
                .max(1),
        });
    });
    let outcome = run_worker_script(start, &mut input);
    let (stdout, stderr) = ENGINE.with(|slot| {
        slot.borrow_mut()
            .take()
            .map(|state| (state.stdout, state.stderr))
            .unwrap_or_default()
    });
    let done = match outcome {
        Ok(value) => json!({ "done": { "ok": value }, "stdout": stdout, "stderr": stderr }),
        Err(error) => json!({ "done": { "error": error }, "stdout": stdout, "stderr": stderr }),
    };
    i32::from(send_to_parent(&done).is_err())
}

#[cfg(test)]
extern "C" fn test_worker() {
    if std::env::var_os(super::WORKER_ENV).is_some() {
        std::process::exit(worker_main());
    }
}

#[cfg(all(test, target_os = "linux"))]
#[used]
#[unsafe(link_section = ".init_array")]
static TEST_WORKER: extern "C" fn() = test_worker;

#[cfg(all(test, target_os = "macos"))]
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static TEST_WORKER: extern "C" fn() = test_worker;
