//! Provider discovery and protocol dialect selection.

use serde_json::{Map, Value};

pub const RESPONSES_PATH: &str = "/responses";

pub const CHAT_COMPLETIONS_PATH: &str = "/chat/completions";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Protocol {
    Responses,
    ChatCompletions,
}

impl Protocol {
    pub fn path(&self) -> &'static str {
        match self {
            Protocol::Responses => RESPONSES_PATH,
            Protocol::ChatCompletions => CHAT_COMPLETIONS_PATH,
        }
    }

    pub fn word(&self) -> &'static str {
        match self {
            Protocol::Responses => "responses",
            Protocol::ChatCompletions => "chat_completions",
        }
    }

    pub fn from_word(word: &str) -> Option<Protocol> {
        match word.trim() {
            "responses" => Some(Protocol::Responses),
            "chat_completions" => Some(Protocol::ChatCompletions),
            _ => None,
        }
    }

    pub fn preferred(confirmed: &[Self], use_responses: bool) -> Option<Self> {
        let preferred = if use_responses { Self::Responses } else { Self::ChatCompletions };
        confirmed.iter().copied().find(|protocol| *protocol == preferred).or_else(|| confirmed.first().copied())
    }

    pub fn label(&self) -> &'static str {
        match self {
            Protocol::Responses => "responses",
            Protocol::ChatCompletions => "chat/completions",
        }
    }
}

pub(crate) fn chat_message(role: &str, content: &str) -> Value {
    let mut message = Map::new();
    message.insert("role".into(), role.into());
    message.insert("content".into(), content.into());
    Value::Object(message)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOutcome {
    pub endpoint: String,
    pub protocols: Vec<Protocol>,
    pub models: Vec<String>,
    pub notes: Vec<String>,
}

impl ScanOutcome {
    pub fn usable(&self) -> bool {
        !self.protocols.is_empty()
    }
}

pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub fn scan(
    endpoint: &str,
    list: impl FnOnce() -> Result<Vec<String>, String>,
    probe: impl Fn(Protocol, &str, &Map<String, Value>) -> (Option<Protocol>, String),
) -> ScanOutcome {
    let endpoint = endpoint.to_string();
    let mut notes = Vec::new();
    let models = match list() {
        Ok(models) => models,
        Err(detail) => {
            notes.push(format!("no model listing: {detail}"));
            return ScanOutcome { endpoint, protocols: Vec::new(), models: Vec::new(), notes };
        }
    };
    let Some(model) = probeable_model(&models).map(str::to_string) else {
        notes.push(if models.is_empty() {
            "the server lists no models; nothing to ask it".into()
        } else {
            "the server lists no model that can answer a turn".into()
        });
        return ScanOutcome { endpoint, protocols: Vec::new(), models, notes };
    };
    let mut protocols = Vec::new();
    for (dialect, body) in
        [(Protocol::Responses, responses_probe_body(&model)), (Protocol::ChatCompletions, chat_probe_body(&model))]
    {
        let (found, note) = probe(dialect, &model, &body);
        notes.push(format!("{}: {note}", dialect.label()));
        if found == Some(dialect) {
            protocols.push(dialect);
        }
    }
    ScanOutcome { endpoint, protocols, models, notes }
}

pub fn likely_chat_model(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    !["embed", "bge", "tts", "whisper", "chatterbox", "rerank", "clip", "tokenizer", "vision-", "-ocr", "llava"]
        .iter()
        .any(|marker| id.contains(marker))
}

fn probeable_model(models: &[String]) -> Option<&str> {
    models.iter().map(String::as_str).find(|id| likely_chat_model(id))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub found: Option<ScanOutcome>,
    pub tried: Vec<ScanOutcome>,
}

impl Discovery {
    pub fn usable(&self) -> bool {
        self.found.is_some()
    }
}

pub fn discover(
    candidates: &[String],
    reachable: impl Fn(&str) -> bool,
    mut scan_one: impl FnMut(&str) -> ScanOutcome,
) -> Discovery {
    let mut tried = Vec::new();
    for candidate in candidates {
        if !reachable(candidate) {
            tried.push(ScanOutcome {
                endpoint: candidate.clone(),
                protocols: Vec::new(),
                models: Vec::new(),
                notes: vec!["nothing is listening on it".into()],
            });
            continue;
        }
        let outcome = scan_one(candidate);
        if outcome.usable() {
            tried.push(outcome.clone());
            return Discovery { found: Some(outcome), tried };
        }
        tried.push(outcome);
    }
    Discovery { found: None, tried }
}

fn responses_probe_body(model: &str) -> Map<String, Value> {
    Map::from_iter([
        ("model".into(), model.into()),
        ("input".into(), "ping".into()),
        ("max_output_tokens".into(), 16.into()),
        ("store".into(), false.into()),
    ])
}

fn chat_probe_body(model: &str) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert("model".into(), model.into());
    body.insert("max_tokens".into(), Value::from(1u32));
    body.insert("messages".into(), Value::Array(vec![chat_message("user", "ping")]));
    body
}

pub fn judge_probe(dialect: Protocol, status: u16, body: &Value) -> (Option<Protocol>, String) {
    let identified = match dialect {
        Protocol::ChatCompletions => body
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(Value::as_object)
            .and_then(|choice| choice.get("message"))
            .is_some(),
        Protocol::Responses => {
            body.get("output").and_then(Value::as_array).is_some()
                || (body.get("object").and_then(Value::as_str) == Some("response")
                    && body.get("id").and_then(Value::as_str).is_some())
        }
    };
    if (200..300).contains(&status) && identified {
        return (Some(dialect), format!("answered {status} with a {} body", dialect.label()));
    }
    let said = match body {
        Value::Object(object) => ["error", "detail", "message"]
            .iter()
            .find_map(|key| object.get(*key))
            .map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .unwrap_or_else(|| format!("a {status} body with no answer in it")),
        other => format!(
            "a {status} {} body",
            match other {
                Value::Null => "empty",
                _ => "non-object",
            }
        ),
    };
    (None, format!("did not answer as a turn request: {said}"))
}
