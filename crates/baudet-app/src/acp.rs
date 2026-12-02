use crate::provider::{configured_backend, endpoint_from_settings};
use crate::session::{
    pump_events,
    tool_turn::{ObservedTurn, ToolTurn},
};
use crate::AppState;
use baudet_core::{ApprovalDecision, ApprovalRequest, Item, ItemKind, ItemStatus, Msg, ThreadEvent};
use baudet_projects::{Catalog, FolderPermission, Project};
use baudet_settings::{
    config::{ContextStrategy, ToolMode},
    Model, Provider, Settings, SettingsFile,
};
use baudet_tool::mcp::McpServers;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::Duration;

#[derive(Deserialize)]
struct Request {
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Initialize {
    protocol_version: u32,
    #[serde(default)]
    client_capabilities: Value,
}

#[derive(Deserialize)]
struct NewSession {
    cwd: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Prompt {
    session_id: String,
    prompt: Vec<ContentBlock>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentBlock {
    Text { text: String },
    ResourceLink { name: String, uri: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cancel {
    session_id: String,
}

struct Session {
    app: AppState,
    settings: Settings,
    cwd: PathBuf,
    project_id: Option<String>,
    storage_lock: Mutex<Option<std::fs::File>>,
    registered: AtomicBool,
    models: Vec<Model>,
    model: Mutex<Option<String>>,
    turn: Mutex<Option<ActiveTurn>>,
}

#[derive(Default)]
struct ActiveTurn {
    cancelled: Arc<AtomicBool>,
    started: bool,
}

impl Session {
    fn new(cwd: PathBuf) -> Result<Self, String> {
        let settings = SettingsFile::default_location().read().settings().clone();
        let endpoint = endpoint_from_settings(&settings)?;
        let backend = configured_backend(&settings, endpoint)?;
        let app = AppState::new(backend, settings.resolved_system_prompt());
        let mut models = Provider::from_settings(&settings)
            .ok()
            .and_then(|provider| provider.list_models().ok())
            .unwrap_or_default();
        let model = settings
            .model
            .clone()
            .filter(|model| !model.trim().is_empty())
            .or_else(|| models.first().map(|model| model.id.clone()));
        if let Some(id) = &model {
            if !models.iter().any(|entry| &entry.id == id) {
                models.insert(0, Model { id: id.clone(), label: None, context_window: None });
            }
        }
        let project_id = Self::linked_project(&cwd).map(|project| project.id);
        app.set_request_choices(model.clone(), settings.reasoning.clone(), settings.max_output_tokens);
        Ok(Self {
            app,
            settings,
            cwd,
            project_id,
            storage_lock: Mutex::new(None),
            registered: AtomicBool::new(false),
            models,
            model: Mutex::new(model),
            turn: Mutex::new(None),
        })
    }

    fn cancel(&self) {
        if let Some(turn) = self.turn.lock().unwrap().as_mut() {
            turn.cancelled.store(true, Ordering::SeqCst);
            if turn.started {
                self.app.cancel_turn();
            }
        }
    }

    fn config_options(&self) -> Value {
        let model = self.model.lock().unwrap();
        if model.is_none() {
            return json!([]);
        }
        let options: Vec<_> =
            self.models.iter().map(|entry| json!({"value": entry.id, "name": entry.display()})).collect();
        json!([{"id":"model","name":"Model","category":"model","type":"select","currentValue":*model,"options":options}])
    }

    fn project(&self) -> Option<Project> {
        (self.settings.tool_mode != ToolMode::Off)
            .then(|| Self::linked_project(&self.cwd))
            .flatten()
            .filter(|project| project.is_granted(FolderPermission::Read))
    }

    fn linked_project(cwd: &std::path::Path) -> Option<Project> {
        let cwd = cwd.canonicalize().ok()?;
        let mut matches = Catalog::open_default().ok()?.list_projects().into_iter().filter(|project| {
            !project.archived
                && project.folder_path.as_ref().and_then(|path| PathBuf::from(path).canonicalize().ok()).as_ref()
                    == Some(&cwd)
        });
        let mut project = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        // Use the canonical path validated against the IDE workspace.
        project.folder_path = Some(cwd.to_str()?.to_owned());
        Some(project)
    }

    fn initialize_storage(&self, id: &str) -> Result<(), String> {
        if self.app.persists() {
            return Ok(());
        }
        let root = baudet_store::data_dir();
        let mut lock = self.storage_lock.lock().unwrap();
        if lock.is_none() {
            *lock = Some(baudet_store::Rollout::hold_for_acp(&root, id).map_err(|error| error.to_string())?);
        }
        self.app.attach_acp_storage(&root, id, self.project_id.as_deref())
    }

    fn save_turn(&self, id: &str, text: &str) -> Result<(), String> {
        if let Some(reason) = self.app.persist() {
            return Err(reason);
        }
        let catalog = Catalog::open_default().map_err(|error| error.to_string())?;
        let (_, messages) = self.app.transcript_len();
        let last_seq = i32::try_from(messages).unwrap_or(i32::MAX);
        if self.registered.load(Ordering::SeqCst) {
            catalog.update_session_progress(id, &self.app.model(), last_seq)
        } else {
            let title = Catalog::derived_title(Some(&Msg::user(text)), id);
            catalog.save_acp_session(id, &self.app.model(), self.app.project().as_deref(), last_seq, title)
        }
        .map_err(|error| error.to_string())?;
        self.registered.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn local_context_turn(
        &self,
        session_id: &str,
        text: &str,
        project: Option<&Project>,
        compaction_updates: bool,
        permissions: Arc<Permissions>,
    ) -> Result<&'static str, String> {
        let cancelled = self.turn.lock().unwrap().as_ref().unwrap().cancelled.clone();
        let active_edit = Arc::new(Mutex::new(None::<String>));
        let approval_edit = Arc::clone(&active_edit);
        let approval_cancel = Arc::clone(&cancelled);
        let approval_session = session_id.to_owned();
        let approval = Arc::new(move |request| {
            let ApprovalRequest::ApplyPatch { path, diff: Some(diff) } = request else {
                return ApprovalDecision::Decline;
            };
            let Some(id) = approval_edit.lock().unwrap().clone() else { return ApprovalDecision::Decline };
            permissions.ask(&approval_session, &id, &path, &diff, &approval_cancel)
        });
        let streamed = Mutex::new(HashSet::new());
        let observer = |event: ObservedTurn<'_>| {
            let update = match event {
                ObservedTurn::Compacted { id, partial } if compaction_updates => json!({
                    "sessionUpdate":"compaction_update","compactionId":id,"status":"completed",
                    "_meta":{"baudet.dev/partial":partial}
                }),
                ObservedTurn::Compacted { .. } => return,
                ObservedTurn::Thread(event) => match event {
                    ThreadEvent::PlanUpdated { entries, .. } => legacy_plan_update(entries),
                    ThreadEvent::ItemDelta { kind: ItemKind::AgentMessage, item_id, delta, .. } => {
                        streamed.lock().unwrap().insert(item_id.clone());
                        message_chunk(delta)
                    }
                    ThreadEvent::ItemCompleted { item: Item::AgentMessage(item), .. }
                        if !item.text.is_empty() && streamed.lock().unwrap().insert(item.item_id.clone()) =>
                    {
                        message_chunk(&item.text)
                    }
                    ThreadEvent::ItemDelta { kind: ItemKind::Reasoning, item_id, delta, .. } => {
                        streamed.lock().unwrap().insert(item_id.clone());
                        thought_chunk(delta)
                    }
                    ThreadEvent::ItemCompleted { item: Item::Reasoning(item), .. }
                        if !item.text.is_empty() && streamed.lock().unwrap().insert(item.item_id.clone()) =>
                    {
                        thought_chunk(&item.text)
                    }
                    ThreadEvent::ItemStarted { item: Item::FileChange(item), .. } => {
                        *active_edit.lock().unwrap() = Some(item.item_id.clone());
                        json!({"sessionUpdate":"tool_call","toolCallId":item.item_id,
                        "name":"edit_file","title":format!("Edit {}", item.path),"kind":"edit","status":"in_progress"})
                    }
                    ThreadEvent::ItemCompleted { item: Item::FileChange(item), .. } => {
                        active_edit.lock().unwrap().take();
                        tool_status(&item.item_id, item.status)
                    }
                    ThreadEvent::ItemStarted { item: Item::ToolCall(item), .. } => {
                        let (title, kind) = match item.tool.as_str() {
                            "read_file" if !item.detail.is_empty() => (format!("Read {}", item.detail), "read"),
                            "read_file" => ("Read file".to_owned(), "read"),
                            "project_files" => ("Explore project files".to_owned(), "search"),
                            _ => (item.tool.clone(), "other"),
                        };
                        json!({"sessionUpdate":"tool_call","toolCallId":item.item_id,"name":item.tool,
                        "title":title,"kind":kind,"status":"in_progress"})
                    }
                    ThreadEvent::ItemCompleted { item: Item::ToolCall(item), .. } => {
                        tool_status(&item.item_id, item.status)
                    }
                    _ => return,
                },
            };
            if notify(session_id, update).is_err() {
                cancelled.store(true, Ordering::SeqCst);
            }
        };
        let mut settings = self.settings.clone();
        settings.tool_mode = ToolMode::Ask;
        let result = self
            .app
            .run_local_context_turn(
                text,
                ToolTurn {
                    project,
                    settings: &settings,
                    servers: &mut McpServers::default(),
                    approval,
                    cancelled: Arc::clone(&cancelled),
                },
                &observer,
            )
            .map_err(|error| error.to_string())?;
        match result.as_deref() {
            None => Ok("end_turn"),
            Some(baudet_tool::tool_loop::APPROVAL_DENIED_REASON) => Ok("end_turn"),
            Some("length" | "max_output_tokens") => Ok("max_tokens"),
            Some(reason) => Err(reason.to_owned()),
        }
    }

    fn stream(&self, session_id: &str, text: &str) -> Result<&'static str, String> {
        if self.turn.lock().unwrap().as_ref().unwrap().cancelled.load(Ordering::SeqCst) {
            return Ok("cancelled");
        }
        let sent = self.app.send_with_context(text, None, &self.settings).map_err(|error| error.to_string())?;
        {
            let mut active = self.turn.lock().unwrap();
            let turn = active.as_mut().unwrap();
            turn.started = true;
            if turn.cancelled.load(Ordering::SeqCst) {
                self.app.cancel_turn();
            }
        }

        let mut streamed = HashSet::new();
        let mut thoughts = HashSet::new();
        let mut result = Err("The provider closed its stream without completing the turn".into());
        let mut output_error = None;
        let reader = sent.take_reader().expect("ACP owns the only stream reader");
        pump_events(&reader, |event| {
            self.app.apply(&event);
            let update = match event {
                ThreadEvent::PlanUpdated { entries, .. } => Some(legacy_plan_update(&entries)),
                ThreadEvent::ItemDelta { kind: ItemKind::AgentMessage, item_id, delta, .. } => {
                    streamed.insert(item_id);
                    Some(message_chunk(&delta))
                }
                ThreadEvent::ItemCompleted { item: Item::AgentMessage(message), .. }
                    if !streamed.contains(&message.item_id) && !message.text.is_empty() =>
                {
                    streamed.insert(message.item_id);
                    Some(message_chunk(&message.text))
                }
                ThreadEvent::ItemDelta { kind: ItemKind::Reasoning, item_id, delta, .. } => {
                    thoughts.insert(item_id);
                    Some(thought_chunk(&delta))
                }
                ThreadEvent::ItemCompleted { item: Item::Reasoning(item), .. }
                    if !item.text.is_empty() && thoughts.insert(item.item_id.clone()) =>
                {
                    Some(thought_chunk(&item.text))
                }
                ThreadEvent::TurnCompleted { final_event, incomplete_reason, .. } => {
                    result = match incomplete_reason {
                        None if final_event.as_deref() == Some("response.completed") || !streamed.is_empty() => {
                            Ok("end_turn")
                        }
                        None => Err("The provider returned no answer".into()),
                        Some(reason) if matches!(reason.as_str(), "length" | "max_output_tokens") => Ok("max_tokens"),
                        Some(reason) => Err(reason),
                    };
                    None
                }
                _ => None,
            };
            if let Some(update) = update {
                if let Err(error) = notify(session_id, update) {
                    output_error = Some(error.to_string());
                    self.cancel();
                }
            }
        });
        self.app.finish();
        output_error.map_or(result, Err)
    }
}

fn legacy_plan_update(entries: &[baudet_core::PlanEntry]) -> Value {
    let entries: Vec<_> = entries
        .iter()
        .map(|entry| {
            use baudet_core::PlanEntryStatus;
            let status = match entry.status {
                PlanEntryStatus::Pending => "pending",
                PlanEntryStatus::InProgress => "in_progress",
                PlanEntryStatus::Completed => "completed",
            };
            json!({"content": entry.content, "status": status, "priority": "medium"})
        })
        .collect();
    json!({"sessionUpdate": "plan", "entries": entries})
}

fn message_chunk(text: &str) -> Value {
    json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}})
}

fn thought_chunk(text: &str) -> Value {
    json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":text}})
}

fn tool_status(id: &str, status: ItemStatus) -> Value {
    let status = if status == ItemStatus::Completed { "completed" } else { "failed" };
    json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":status})
}

fn notify(session_id: &str, update: Value) -> io::Result<()> {
    send(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session_id,"update":update}}))
}

#[derive(Default)]
struct Permissions {
    next_id: AtomicUsize,
    waiting: Mutex<HashMap<String, mpsc::Sender<ApprovalDecision>>>,
}

impl Permissions {
    fn ask(&self, session: &str, tool: &str, path: &str, diff: &str, cancelled: &AtomicBool) -> ApprovalDecision {
        let id = format!("baudet-permission-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let (sender, receiver) = mpsc::channel();
        self.waiting.lock().unwrap().insert(id.clone(), sender);
        let mut decision = ApprovalDecision::Decline;
        if send(&json!({
            "jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{
                "sessionId":session,"toolCall":{"toolCallId":tool,"title":format!("Edit {path}"),"kind":"edit",
                    "content":[{"type":"content","content":{"type":"text","text":format!("```diff\n{diff}\n```")}}]},
                "options":[{"optionId":"accept","name":"Apply change","kind":"allow_once"},
                           {"optionId":"decline","name":"Reject change","kind":"reject_once"}]
            }
        }))
        .is_ok()
        {
            while !cancelled.load(Ordering::SeqCst) {
                match receiver.recv_timeout(Duration::from_millis(50)) {
                    Ok(reply) => {
                        decision = reply;
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        }
        self.waiting.lock().unwrap().remove(&id);
        decision
    }

    fn resolve(&self, message: &Value) {
        let Some(id) = message["id"].as_str() else { return };
        let Some(sender) = self.waiting.lock().unwrap().remove(id) else { return };
        let outcome = &message["result"]["outcome"];
        let accepted =
            message.get("error").is_none() && outcome["outcome"] == "selected" && outcome["optionId"] == "accept";
        let _ = sender.send(if accepted { ApprovalDecision::Accept } else { ApprovalDecision::Decline });
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetConfig {
    session_id: String,
    config_id: String,
    value: String,
}

fn send(message: &Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, message)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn reply(id: &Value, result: Value) -> io::Result<()> {
    send(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn error(id: &Value, code: i32, message: impl AsRef<str>) -> io::Result<()> {
    send(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.as_ref()}}))
}

#[derive(Default)]
struct Agent {
    initialized: bool,
    compaction_updates: bool,
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    permissions: Arc<Permissions>,
}

impl Agent {
    fn dispatch(&mut self, request: Request) -> io::Result<()> {
        let Request { jsonrpc, id, method, params } = request;
        if jsonrpc != "2.0" || id.as_ref().is_some_and(|id| !id.is_string() && !id.is_number()) {
            return error(&Value::Null, -32600, "Invalid Request");
        }
        let Some(id) = id else {
            if self.initialized && method == "session/cancel" {
                if let Ok(Cancel { session_id }) = serde_json::from_value(params) {
                    if let Some(session) = self.sessions.lock().unwrap().get(&session_id).cloned() {
                        session.cancel();
                    }
                }
            }
            return Ok(());
        };

        if method == "initialize" {
            let Ok(Initialize { protocol_version, client_capabilities }) = serde_json::from_value(params) else {
                return error(&id, -32602, "Expected protocolVersion");
            };
            if protocol_version == 0 {
                return error(&id, -32602, "Invalid protocolVersion");
            }
            self.initialized = true;
            self.compaction_updates = client_capabilities["session"]["compaction"].is_object();
            return reply(
                &id,
                json!({
                    "protocolVersion": 1,
                    "agentInfo": {"name": "baudet", "title": "Baudet", "version": env!("CARGO_PKG_VERSION")},
                    "agentCapabilities": {},
                    "authMethods": []
                }),
            );
        }
        if !self.initialized {
            return error(&id, -32600, "Initialize the ACP connection first");
        }

        match method.as_str() {
            "session/new" => {
                let Ok(NewSession { cwd }) = serde_json::from_value(params) else {
                    return error(&id, -32602, "Expected cwd");
                };
                if !cwd.is_absolute() {
                    return error(&id, -32602, "cwd must be an absolute path");
                }
                let session_id = baudet_projects::new_session_id();
                let sessions = Arc::clone(&self.sessions);
                let worker_id = id.clone();
                let worker = std::thread::Builder::new().name("baudet-acp-session".into()).spawn(move || {
                    let result = match Session::new(cwd) {
                        Ok(session) => {
                            let options = session.config_options();
                            sessions.lock().unwrap().insert(session_id.clone(), Arc::new(session));
                            reply(&worker_id, json!({"sessionId":session_id,"configOptions":options}))
                        }
                        Err(reason) => error(&worker_id, -32603, reason),
                    };
                    if let Err(error) = result {
                        eprintln!("Baudet ACP: {error}");
                    }
                });
                match worker {
                    Ok(_) => Ok(()),
                    Err(reason) => error(&id, -32603, reason.to_string()),
                }
            }
            "session/set_config_option" => {
                let Ok(SetConfig { session_id, config_id, value }) = serde_json::from_value(params) else {
                    return error(&id, -32602, "Expected sessionId, configId and model value");
                };
                let Some(session) = self.sessions.lock().unwrap().get(&session_id).cloned() else {
                    return error(&id, -32602, "Unknown session");
                };
                if config_id != "model" || !session.models.iter().any(|model| model.id == value) {
                    return error(&id, -32602, "Unknown model option");
                }
                let turn = session.turn.lock().unwrap();
                if turn.is_some() {
                    return error(&id, -32602, "Stop the current prompt before changing the model");
                }
                session.app.set_request_choices(
                    Some(value.clone()),
                    session.settings.reasoning.clone(),
                    session.settings.max_output_tokens,
                );
                *session.model.lock().unwrap() = Some(value);
                reply(&id, json!({"configOptions": session.config_options()}))
            }
            "session/prompt" => {
                let Ok(Prompt { session_id, prompt }) = serde_json::from_value(params) else {
                    return error(&id, -32602, "Expected sessionId and text or resource-link prompt blocks");
                };
                let Some(session) = self.sessions.lock().unwrap().get(&session_id).cloned() else {
                    return error(&id, -32602, "Unknown session");
                };
                let text = prompt
                    .into_iter()
                    .map(|block| match block {
                        ContentBlock::Text { text } => text,
                        ContentBlock::ResourceLink { name, uri } => format!("Resource reference: {name} ({uri})"),
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if text.trim().is_empty() {
                    return error(&id, -32602, "Prompt text is empty");
                }
                {
                    let mut turn = session.turn.lock().unwrap();
                    if turn.is_some() {
                        return error(&id, -32603, "This session already has a running prompt");
                    }
                    *turn = Some(ActiveTurn::default());
                }
                let worker_session = Arc::clone(&session);
                let permissions = Arc::clone(&self.permissions);
                let compaction_updates = self.compaction_updates;
                let worker_id = id.clone();
                let worker = std::thread::Builder::new().name("baudet-acp-prompt".into()).spawn(move || {
                    let storage = worker_session.initialize_storage(&session_id);
                    let project = worker_session.project();
                    let result = if project.is_some()
                        || worker_session.settings.context_strategy == ContextStrategy::AutoCompact
                    {
                        worker_session.local_context_turn(
                            &session_id,
                            &text,
                            project.as_ref(),
                            compaction_updates,
                            permissions,
                        )
                    } else {
                        worker_session.stream(&session_id, &text)
                    };
                    if let Err(reason) = storage.and_then(|()| worker_session.save_turn(&session_id, &text)) {
                        eprintln!("Baudet ACP: could not save chat {session_id}: {reason}");
                    }
                    let mut turn = worker_session.turn.lock().unwrap();
                    let cancelled = turn.take().is_some_and(|active| active.cancelled.load(Ordering::SeqCst));
                    if result.is_ok() && !cancelled {
                        let context = worker_session.app.context_status(&worker_session.settings, project.is_some());
                        if let Some(size) = context.context_window.filter(|size| *size > 0) {
                            if let Err(error) = notify(
                                &session_id,
                                json!({
                                    "sessionUpdate": "usage_update", "used": context.reading.used, "size": size
                                }),
                            ) {
                                eprintln!("Baudet ACP: {error}");
                            }
                        }
                    }
                    let response = match result {
                        _ if cancelled => reply(&worker_id, json!({"stopReason": "cancelled"})),
                        Ok(reason) => reply(&worker_id, json!({"stopReason": reason})),
                        Err(reason) => error(&worker_id, -32603, reason),
                    };
                    if let Err(error) = response {
                        eprintln!("Baudet ACP: {error}");
                    }
                });
                if let Err(reason) = worker {
                    *session.turn.lock().unwrap() = None;
                    return error(&id, -32603, reason.to_string());
                }
                Ok(())
            }
            _ => error(&id, -32601, "Method not found"),
        }
    }
}

pub fn cli_main(args: impl Iterator<Item = std::ffi::OsString>) {
    if let Err(error) = run_cli(args) {
        eprintln!("Baudet ACP: {error}");
        std::process::exit(if error.kind() == io::ErrorKind::InvalidInput { 2 } else { 1 });
    }
}

fn run_cli(mut args: impl Iterator<Item = std::ffi::OsString>) -> io::Result<()> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "usage: baudet-ui --acp [--home <folder>]");
    let home = match args.next() {
        None => None,
        Some(arg) if arg == "--home" => Some(
            args.next()
                .filter(|value| !value.is_empty() && !value.to_string_lossy().starts_with("--"))
                .ok_or_else(invalid)?,
        ),
        Some(arg) => Some(
            arg.to_str()
                .and_then(|value| value.strip_prefix("--home="))
                .filter(|value| !value.is_empty())
                .map(std::ffi::OsString::from)
                .ok_or_else(invalid)?,
        ),
    };
    if args.next().is_some() {
        return Err(invalid());
    }
    if let Some(home) = home {
        baudet_store::set_data_dir(PathBuf::from(home))?;
    }
    run_stdio()
}

fn run_stdio() -> io::Result<()> {
    let mut agent = Agent::default();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let message = match serde_json::from_str::<Value>(&line) {
            Ok(message) => message,
            Err(_) => {
                error(&Value::Null, -32700, "Parse error")?;
                continue;
            }
        };
        if message["jsonrpc"] == "2.0"
            && message.get("method").is_none()
            && (message.get("result").is_some() || message.get("error").is_some())
        {
            agent.permissions.resolve(&message);
            continue;
        }
        match serde_json::from_value::<Request>(message) {
            Ok(request) => agent.dispatch(request)?,
            Err(_) => error(&Value::Null, -32600, "Invalid Request")?,
        }
    }
    for session in agent.sessions.lock().unwrap().values() {
        session.cancel();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use baudet_core::{PlanEntry, PlanEntryStatus};

    #[test]
    fn given_a_plan_in_progress_when_reported_to_acp_then_its_entry_uses_acp_status_and_priority() {
        let update = legacy_plan_update(&[PlanEntry::new("Check the result", PlanEntryStatus::InProgress)]);

        assert_eq!(
            update,
            json!({"sessionUpdate":"plan","entries":[
                {"content":"Check the result","status":"in_progress","priority":"medium"}
            ]})
        );
    }
}
