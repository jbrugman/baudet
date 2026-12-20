use crate::openai::REASONING_NONE;
use baudet_core::Msg;
use serde_json::{Map, Value};

pub use baudet_provider::{
    discover, judge_probe, likely_chat_model, scan, Discovery, Protocol, ScanOutcome, CHAT_COMPLETIONS_PATH,
    PROBE_TIMEOUT,
};

// Chat uses message content parts and a different token-limit field from Responses.
pub fn chat_request_body(shape: &crate::openai::RequestShape<'_>) -> Map<String, Value> {
    let mut body = Map::new();
    crate::openai::insert_sampling(&mut body, shape);
    crate::openai::insert_thinking_template(&mut body, shape.enable_thinking);
    body.insert("model".into(), shape.model.into());
    body.insert("stream".into(), Value::Bool(true));
    let mut stream_options = Map::new();
    stream_options.insert("include_usage".into(), Value::Bool(true));
    body.insert("stream_options".into(), Value::Object(stream_options));
    if let Some(tokens) = shape.max_output_tokens.filter(|t| *t > 0) {
        body.insert("max_tokens".into(), Value::from(tokens));
    }
    if let Some(effort) = shape.reasoning.filter(|effort| !effort.is_empty()) {
        body.insert("reasoning_effort".into(), effort.into());
    }
    if let Some(Ok(Value::Array(definitions))) = shape.tools.map(serde_json::from_str::<Value>) {
        let tools = definitions
            .into_iter()
            .filter_map(|definition| {
                let Value::Object(mut function) = definition else { return None };
                if function.remove("type").as_ref().and_then(Value::as_str) != Some("function") {
                    return None;
                }
                Some(serde_json::json!({ "type": "function", "function": function }))
            })
            .collect::<Vec<_>>();
        if !tools.is_empty() {
            body.insert("tools".into(), Value::Array(tools));
        }
    }

    let mut messages = Vec::new();
    if !shape.system.is_empty() {
        messages.push(chat_message("system", shape.system));
    }
    for message in shape.history {
        if message.role != "system" {
            messages.push(chat_message(&message.role, &message.content));
        }
    }
    messages.push(match shape.image {
        None => chat_message("user", shape.user_text),
        Some(image) => {
            let mut parts = Vec::new();
            if !shape.user_text.is_empty() {
                let mut part = Map::new();
                part.insert("type".into(), Value::String("text".into()));
                part.insert("text".into(), shape.user_text.into());
                parts.push(Value::Object(part));
            }
            let mut part = Map::new();
            part.insert("type".into(), Value::String("image_url".into()));
            let mut url = Map::new();
            url.insert("url".into(), image.into());
            part.insert("image_url".into(), Value::Object(url));
            parts.push(Value::Object(part));
            let mut message = Map::new();
            message.insert("role".into(), Value::String("user".into()));
            message.insert("content".into(), Value::Array(parts));
            Value::Object(message)
        }
    });
    body.insert("messages".into(), Value::Array(messages));
    body
}

fn chat_message(role: &str, content: &str) -> Value {
    let mut message = Map::new();
    message.insert("role".into(), role.into());
    message.insert("content".into(), content.into());
    Value::Object(message)
}

pub fn chat_summary_body(model: &str, system: &str, user_text: &str, max_tokens: u32) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("model".into(), model.into());
    body.insert("max_tokens".into(), Value::from(max_tokens.max(1)));
    body.insert("reasoning_effort".into(), REASONING_NONE.into());
    let mut messages = Vec::new();
    if !system.is_empty() {
        messages.push(chat_message("system", system));
    }
    messages.push(chat_message("user", user_text));
    body.insert("messages".into(), Value::Array(messages));
    body
}

// The orchestrator supplies newest-first events. The wire uses oldest-first messages.
pub fn wire_history(history: &[baudet_core::ThreadEvent]) -> Vec<Msg> {
    let mut messages: Vec<Msg> = history
        .iter()
        .filter_map(|event| match event {
            baudet_core::ThreadEvent::ItemCompleted { item, .. } => match item {
                baudet_core::Item::UserMessage(message) if !message.text.trim().is_empty() => {
                    Some(Msg::user(message.text.clone()))
                }
                baudet_core::Item::AgentMessage(message) if !message.text.trim().is_empty() => {
                    Some(Msg::assistant(message.text.clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .collect();
    messages.reverse();
    messages
}

pub fn is_error_body(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            object.contains_key("error") || object.contains_key("detail") || object.contains_key("message")
        }
        _ => false,
    }
}
