use serde_json::{Value, json};

pub(crate) fn reply(text: &str, stop: &str) -> String {
    reply_with_usage(text, stop, json!({}))
}

pub(crate) fn reply_with_usage(text: &str, stop: &str, usage: Value) -> String {
    let events = [
        json!({"type":"message_start","message":{"usage":usage}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":stop}}),
        json!({"type":"message_stop"}),
    ];
    sse_reply(&events)
}

pub(crate) fn sse_reply(events: &[Value]) -> String {
    let body = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect::<String>();
    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}")
}

pub(crate) fn bash_batch(commands: &[(&str, &str)]) -> String {
    tool_batch(
        commands
            .iter()
            .map(|(id, command)| (*id, "bash", json!({"command":command}))),
    )
}

pub(crate) fn tool_batch<'a>(calls: impl IntoIterator<Item = (&'a str, &'a str, Value)>) -> String {
    let mut events = vec![json!({"type":"message_start","message":{"usage":{}}})];
    for (index, (id, name, input)) in calls.into_iter().enumerate() {
        events.extend([
            json!({"type":"content_block_start","index":index,"content_block":{
                "type":"tool_use","id":id,"name":name,"input":{}
            }}),
            json!({"type":"content_block_delta","index":index,"delta":{
                "type":"input_json_delta","partial_json":input.to_string()
            }}),
            json!({"type":"content_block_stop","index":index}),
        ]);
    }
    events.extend([
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ]);
    let body = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>();
    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}")
}
