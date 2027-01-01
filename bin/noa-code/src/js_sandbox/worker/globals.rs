use std::io;

use boa_engine::object::builtins::JsPromise;
use boa_engine::{
    Context, JsArgs, JsError, JsNativeError, JsResult, JsValue, NativeFunction, js_string,
};
use serde_json::{Value, json};

use super::{ENGINE, format_js_error, queue_for_parent};

fn bridge_error(error: io::Error) -> JsError {
    JsNativeError::error()
        .with_message(format!("JavaScript host bridge failed: {error}"))
        .into()
}

fn bridge_arguments(args: &[JsValue], context: &mut Context) -> JsResult<(String, Value)> {
    let op = args
        .get_or_undefined(0)
        .to_string(context)?
        .to_std_string_escaped();
    let payload = args
        .get_or_undefined(1)
        .to_json(context)?
        .unwrap_or(Value::Null);
    Ok((op, payload))
}

fn host_call_native(_this: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let (op, payload) = bridge_arguments(args, context)?;
    let (promise, resolvers) = JsPromise::new_pending(context);
    let id = ENGINE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut().expect("sandbox engine state");
        let id = state.next_id;
        state.next_id = id.wrapping_add(1);
        state.resolvers.insert(id, resolvers);
        id
    });
    queue_for_parent(json!({ "call": id, "op": op, "payload": payload })).map_err(bridge_error)?;
    Ok(promise.into())
}

fn host_notify_native(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let (op, payload) = bridge_arguments(args, context)?;
    queue_for_parent(json!({ "notify": op, "payload": payload })).map_err(bridge_error)?;
    Ok(JsValue::undefined())
}

fn console_write_native(
    stderr: bool,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    let mut parts = Vec::with_capacity(args.len());
    for arg in args {
        if let Some(s) = arg.as_string() {
            parts.push(s.to_std_string_escaped());
        } else if let Ok(Some(json_val)) = arg.to_json(context) {
            match json_val {
                Value::String(text) => parts.push(text),
                other => parts.push(other.to_string()),
            }
        } else {
            parts.push(arg.to_string(context)?.to_std_string_escaped());
        }
    }
    let line = parts.join(" ");
    ENGINE.with(|slot| {
        let mut guard = slot.borrow_mut();
        if let Some(state) = guard.as_mut() {
            let target = if stderr {
                &mut state.stderr
            } else {
                &mut state.stdout
            };
            if !target.is_empty() {
                target.push('\n');
            }
            target.push_str(&line);
        }
    });
    Ok(JsValue::undefined())
}

fn console_log_native(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    console_write_native(false, args, context)
}

fn console_error_native(
    _this: &JsValue,
    args: &[JsValue],
    context: &mut Context,
) -> JsResult<JsValue> {
    console_write_native(true, args, context)
}

type NativeHost = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;

pub(super) fn new_context(start: &Value) -> Result<Context, String> {
    let mut context = Context::default();
    if let Some(limit) = start["loop_iteration_limit"].as_u64() {
        context.runtime_limits_mut().set_loop_iteration_limit(limit);
    }
    if let Some(limit) = start["recursion_limit"]
        .as_u64()
        .and_then(|limit| usize::try_from(limit).ok())
    {
        context.runtime_limits_mut().set_recursion_limit(limit);
    }
    let bindings = [
        (js_string!("__host_call"), 2, host_call_native as NativeHost),
        (js_string!("__host_notify"), 2, host_notify_native),
        (js_string!("__console_log"), 0, console_log_native),
        (js_string!("__console_error"), 0, console_error_native),
    ];
    for (name, length, function) in bindings {
        context
            .register_global_builtin_callable(
                name,
                length,
                NativeFunction::from_copy_closure(function),
            )
            .map_err(|error| format_js_error(&error, &mut context))?;
    }
    Ok(context)
}
