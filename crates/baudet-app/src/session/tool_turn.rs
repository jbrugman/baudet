use super::{failed, history_events, receive_turn, AppState, RequestChoices, TurnBusy};
use crate::compaction::{summarize, CompactionOutcome, CompactionPlan, Compactor};
use baudet_agent::call_extractor::{protocol_for, ExtraTool};
use baudet_agent::tool::{approved, Tool, ToolCall, ToolContext, ToolRegistry};
use baudet_agent::tool_loop::{ItemSink, LoopOutcome, LoopRun, ToolLoop};
use baudet_agent::turn_source::{TurnFuture, TurnRequest, TurnSource};
use baudet_backend::{Backend, SendRequest};
use baudet_core::{
    AgentMessageItem, ApprovalDecision, ApprovalRequest, CommandExecutionItem, ErrorItem, FileChangeItem, ImageItem,
    Item, ItemKind, ItemStatus, Msg, ReasoningItem, ThreadEvent, ToolCallItem, UserMessageItem,
};
use baudet_projects::{agent_instructions::AgentInstructions, tool_gate, FolderPermission, Project};
use baudet_settings::{config::ToolMode, Settings};
use baudet_store::ContextStrategy;
use baudet_tool::{
    edit_file::EditFileTool,
    execute_tool::ExecuteTool,
    folder_boundary::{FolderBoundary, Resolved},
    git_tool::GitTool,
    mcp::McpServers,
    project_files::ProjectFilesTool,
    read_file::ReadFileTool,
};
use std::collections::{HashSet, VecDeque};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};

pub type RequestApproval = dyn Fn(ApprovalRequest) -> ApprovalDecision + Send + Sync;

pub struct ToolTurn<'a> {
    pub project: Option<&'a Project>,
    pub settings: &'a Settings,
    pub servers: &'a mut McpServers,
    pub approval: Arc<RequestApproval>,
    pub cancelled: Arc<AtomicBool>,
}

pub(crate) enum ObservedTurn<'a> {
    Thread(&'a ThreadEvent),
    Compacted { id: &'a str, partial: bool },
}

type TurnObserver<'a> = dyn Fn(ObservedTurn<'_>) + Sync + 'a;

enum TurnTools<'a> {
    None,
    Full,
    Local { files: bool, observe: &'a TurnObserver<'a> },
}

impl AppState {
    pub fn tools_active(settings: &Settings, project: Option<&Project>) -> bool {
        settings.tool_mode != ToolMode::Off
            && (tool_gate::decide(true, project).is_active()
                || settings.mcp_servers.iter().any(|server| server.enabled && server.valid()))
    }

    pub fn run_tools(&self, text: &str, image: Option<&str>, run: ToolTurn<'_>) -> Result<Option<String>, TurnBusy> {
        self.run_context_turn(text, image, None, run, true)
    }

    pub fn run_auto_chat(
        &self,
        text: &str,
        image: Option<&str>,
        run: ToolTurn<'_>,
    ) -> Result<Option<String>, TurnBusy> {
        self.run_context_turn(text, image, None, run, false)
    }

    pub fn run_context_turn(
        &self,
        text: &str,
        image: Option<&str>,
        thumbnail: Option<String>,
        run: ToolTurn<'_>,
        use_tools: bool,
    ) -> Result<Option<String>, TurnBusy> {
        self.run_steerable_context_turn(text, image, thumbnail, run, use_tools, None)
    }

    pub fn run_steerable_context_turn(
        &self,
        text: &str,
        image: Option<&str>,
        thumbnail: Option<String>,
        run: ToolTurn<'_>,
        use_tools: bool,
        steering: Option<&Mutex<VecDeque<String>>>,
    ) -> Result<Option<String>, TurnBusy> {
        if use_tools {
            if !Self::tools_active(run.settings, run.project) {
                return Err(TurnBusy);
            }
        } else if run.settings.context_strategy != baudet_settings::config::ContextStrategy::AutoCompact {
            return Err(TurnBusy);
        }
        self.live_turns.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).map_err(|_| TurnBusy)?;
        let tools = if use_tools { TurnTools::Full } else { TurnTools::None };
        let result = self.tool_turn(text, image, thumbnail, run, tools, steering);
        self.finish();
        result
    }

    pub(crate) fn run_local_context_turn(
        &self,
        text: &str,
        run: ToolTurn<'_>,
        observe: &TurnObserver<'_>,
    ) -> Result<Option<String>, TurnBusy> {
        self.live_turns.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).map_err(|_| TurnBusy)?;
        let tools = TurnTools::Local { files: run.project.is_some(), observe };
        let result = self.tool_turn(text, None, None, run, tools, None);
        self.finish();
        result
    }

    fn tool_turn(
        &self,
        text: &str,
        image: Option<&str>,
        thumbnail: Option<String>,
        run: ToolTurn<'_>,
        tools_mode: TurnTools<'_>,
        steering: Option<&Mutex<VecDeque<String>>>,
    ) -> Result<Option<String>, TurnBusy> {
        let use_tools = matches!(tools_mode, TurnTools::Full | TurnTools::Local { files: true, .. });
        let local_replay = matches!(tools_mode, TurnTools::Local { .. });
        let full_tools = matches!(tools_mode, TurnTools::Full);
        let observe = match tools_mode {
            TurnTools::Local { observe, .. } => Some(observe),
            _ => None,
        };
        let turn_id = format!("tu_{}", self.turn_counter.fetch_add(1, Ordering::SeqCst) + 1);
        let sink = Sink {
            app: self,
            turn: turn_id.clone(),
            cancelled: Arc::clone(&run.cancelled),
            counter: AtomicUsize::new(0),
            reply: Mutex::new(None),
            observe,
        };
        sink.completed(Item::UserMessage(UserMessageItem {
            thumbnail,
            created_at_ms: None,
            item_id: format!("{turn_id}/user"),
            text: text.to_owned(),
            status: ItemStatus::Completed,
        }));
        // The tool loop owns model history. The sink writes display items only.
        let (history, summary, previous) = {
            let mut active = self.sessions.active();
            active.messages.push(Msg::user(text));
            (active.messages.clone(), active.summary.clone(), active.previous_response_id.clone())
        };

        let project = run.project.filter(|_| use_tools && tool_gate::decide(true, run.project).is_active());
        let root = project.and_then(|project| project.folder_path.as_deref());
        let read = project.is_some_and(|project| project.is_granted(FolderPermission::Read));
        let write = project.is_some_and(|project| project.is_granted(FolderPermission::Write));
        let exec = project.is_some_and(|project| project.is_granted(FolderPermission::Execute));
        let s = run.settings;
        let git_writes = read && write;
        let git = if git_writes { GitTool::with_writes() } else { GitTool::read_only() };
        let mut tools: Vec<Box<dyn Tool + Send + Sync>> = Vec::new();
        if read {
            tools.push(Box::new(ReadFileTool));
            if local_replay {
                tools.push(Box::new(ProjectFilesTool));
            }
            if full_tools {
                tools.push(Box::new(git));
            }
        }
        if read && write {
            tools.push(Box::new(EditFileTool));
        }
        if exec {
            tools.push(Box::new(if full_tools { ExecuteTool::for_project(git) } else { ExecuteTool::for_acp() }));
        }
        if full_tools {
            tools.extend(run.servers.tools(&s.mcp_servers, &run.cancelled));
            for error in run.servers.take_new_startup_errors() {
                sink.completed(Item::Error(ErrorItem {
                    item_id: sink.next_item_id(),
                    message: format!("MCP server `{}`: {}", error.server, error.error),
                    status: ItemStatus::Failed,
                }));
            }
        }
        let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
        let extra: Vec<ExtraTool> = tools
            .iter()
            .filter(|tool| tool.name().starts_with("mcp__"))
            .map(|tool| ExtraTool {
                name: tool.name().to_owned(),
                description: tool.description().to_owned(),
                parameters: tool.parameters().to_string(),
            })
            .collect();
        let codex_mode = full_tools && exec && project.is_some_and(Project::codex_mode_enabled);
        let trust_elevated = codex_mode && project.is_some_and(Project::trust_elevated_enabled);
        let mut system = s.resolved_system_prompt().to_owned();
        if use_tools {
            system.push_str("\n\n");
            system.push_str(&protocol_for(&names, &extra, git_writes));
            if codex_mode {
                let example = if cfg!(windows) { "mvnw.cmd test" } else { "./mvnw test" };
                system.push_str(&format!(
                    "\nThis project allows you to request elevated shell access. For example, use elevated: true with {example} when it needs to download dependencies."
                ));
                system.push_str(if trust_elevated {
                    " The user trusts this project, so an elevated request runs without asking."
                } else {
                    " Each request requires user approval."
                });
            }
        }
        let registry = ToolRegistry::new(tools);
        let instructions = project.and_then(AgentInstructions::open);
        let ctx = tool_context(run, root, read, write, exec, codex_mode, trust_elevated);
        let choices = self.choices.lock().unwrap().clone();
        let backend = self.backend();
        let limits = Self::context_limits(&*backend, s, &choices);
        let previous = previous.as_deref().filter(|_| !local_replay && Self::server_session_eligible(s, &limits));
        let context_ceiling =
            if limits.strategy == ContextStrategy::StopAtLimit { limits.context_ceiling() } else { 0 };
        let allowance = if context_ceiling == 0 { limits.fold_ceiling() as u64 } else { context_ceiling };
        let max_guidance = if allowance == 0 { 8_192 } else { (allowance / 4).min(8_192) as usize };
        let guidance_state = Mutex::new((HashSet::new(), max_guidance));
        let guidance = |calls: &[ToolCall]| {
            let mut state = guidance_state.lock().unwrap();
            let (seen, remaining) = &mut *state;
            let mut presented = HashSet::new();
            let mut notes = Vec::with_capacity(calls.len());
            for call in calls {
                let mut note = String::new();
                if let Some((instructions, file)) = instructions
                    .as_ref()
                    .zip(call.arg_str("file"))
                    .filter(|_| matches!(call.tool.as_str(), "read_file" | "edit_file"))
                {
                    let target = root.map(std::path::Path::new).and_then(|root| {
                        match FolderBoundary::resolve_file_within(root, file) {
                            Resolved::Inside(file) => file.strip_prefix(root).ok().map(std::path::Path::to_path_buf),
                            Resolved::Refused(_) => None,
                        }
                    });
                    for (path, text) in target.into_iter().flat_map(|path| instructions.scoped_documents(&path)) {
                        if seen.contains(&path) {
                            continue;
                        }
                        if presented.contains(&path) {
                            note.push_str(&format!("Apply {} supplied in this tool batch.\n", path.display()));
                            continue;
                        }
                        let text = match text {
                            Ok(text) => text,
                            Err(error) => {
                                note.push_str(&format!(
                                    "Cannot load {}: {error}. Ask the user to resolve this.\n",
                                    path.display()
                                ));
                                continue;
                            }
                        };
                        let document = format!(
                            "Project guidance from {} (more specific rules take precedence):\n{text}\n",
                            path.display()
                        );
                        if document.len() > *remaining {
                            note.push_str(&format!(
                                "{} exceeds the scoped guidance budget. Ask the user to shorten it.\n",
                                path.display()
                            ));
                            continue;
                        }
                        *remaining -= document.len();
                        presented.insert(path);
                        note.push_str(&document);
                    }
                }
                notes.push((!note.is_empty()).then_some(note));
            }
            seen.extend(presented);
            notes
        };
        let source = Source {
            backend: &*backend,
            choices,
            system,
            replay: Mutex::new(Replay {
                summary,
                folded: 0,
                partial: false,
                prefix: Vec::new(),
                initial_len: history.len(),
            }),
            limits,
            cancelled: Arc::clone(&ctx.1),
            compacting: &self.auto_compacting,
        };
        let outcome = tokio::runtime::Builder::new_current_thread().build().expect("local tool runtime").block_on(
            ToolLoop::new(&source, &registry, s.max_tool_iterations)
                .chain_response_id(previous.is_some())
                .require_completion(use_tools)
                .with_steering(steering)
                .with_call_guidance(&guidance)
                .context_ceiling(context_ceiling)
                .run(&mut LoopRun {
                    history: &history,
                    ctx: &ctx.0,
                    previous_response_id: previous,
                    image,
                    on_delta: Box::new(|_| {}),
                    on_reasoning: Box::new(|_| {}),
                    on_message: Box::new(|_| {}),
                    sink: &sink,
                }),
        );
        // A stopped turn already shows its rows as interrupted, so it is not reported as a failure.
        let stopped = ctx.1.load(Ordering::Relaxed);
        let (messages, response_id, usage, final_event, end_turn, message_phase, mut failure) = match outcome {
            LoopOutcome::Completed { messages, final_turn, .. } => (
                messages,
                final_turn.response_id,
                final_turn.usage,
                final_turn.final_event,
                final_turn.end_turn,
                final_turn.message_phase,
                final_turn.incomplete_reason,
            ),
            LoopOutcome::CapReached { messages, incomplete_reason, .. } => {
                (messages, None, None, None, None, None, Some(incomplete_reason))
            }
        };
        {
            let mut active = self.sessions.active();
            let mut messages = messages.into_iter().peekable();
            while let Some(message) = messages.next() {
                if keep_tool_history_message(&message, messages.peek()) {
                    active.messages.push(message);
                }
            }
            if baudet_core::error::looks_like_context_overflow(failure.as_deref()) {
                // The server's last response may predate the locally preserved tool results.
                active.previous_response_id = None;
            }
        }
        let replay = source.replay.into_inner().unwrap();
        if replay.folded > 0 {
            let retained = {
                let active = self.sessions.active();
                active
                    .messages
                    .strip_prefix(replay.prefix.as_slice())
                    .map(|tail| replay.retained(tail, text).into_owned())
            };
            let saved = retained
                .ok_or_else(|| "the compacted history changed before it could be saved".to_owned())
                .and_then(|retained| {
                    self.commit_compacted_context(&retained, replay.summary.as_deref().unwrap())
                        .map_err(|error| error.to_string())
                });
            if let Err(error) = saved {
                failure = Some(format!("Automatic compaction could not be saved: {error}"));
            } else if let Some(observe) = observe {
                observe(ObservedTurn::Compacted { id: &turn_id, partial: replay.partial });
            }
        }
        if !stopped {
            self.apply(&ThreadEvent::TurnCompleted {
                thread_id: "th_1".into(),
                turn_id,
                response_id,
                usage,
                final_event,
                end_turn,
                message_phase,
                incomplete_reason: failure.clone(),
            });
        }
        Ok(failure)
    }
}

fn keep_tool_history_message(message: &Msg, next: Option<&Msg>) -> bool {
    !message.content.trim().is_empty()
        || (message.role == "assistant" && next.is_some_and(|msg| msg.native_call.is_some()))
}

fn tool_context(
    run: ToolTurn<'_>,
    root: Option<&str>,
    read: bool,
    write: bool,
    exec: bool,
    codex_mode: bool,
    trust_elevated: bool,
) -> (ToolContext, Arc<AtomicBool>) {
    let mut ctx = root.map_or_else(ToolContext::default, |root| ToolContext::for_folder(root, read, write, exec));
    let s = run.settings;
    let approval = Arc::clone(&run.approval);
    let stopped = Arc::clone(&run.cancelled);
    let automatic = s.tool_mode == ToolMode::Auto;
    ctx.approve = Box::new(move |path, diff| {
        let stopped = Arc::clone(&stopped);
        approved(&move || stopped.load(Ordering::Relaxed), || {
            automatic
                || matches!(
                    approval(ApprovalRequest::ApplyPatch { path: path.into(), diff: Some(diff.into()) }),
                    ApprovalDecision::Accept
                )
        })
    });
    let approval = Arc::clone(&run.approval);
    let stopped = Arc::clone(&run.cancelled);
    let pinned = Arc::new(Mutex::new(s.auto_allow_commands.clone()));
    let approval_pins = Arc::clone(&pinned);
    let request_command = move |command: &str, cwd: &str, timeout, pin: Option<&str>, reason: Option<&str>| {
        let stopped = Arc::clone(&stopped);
        approved(&move || stopped.load(Ordering::Relaxed), || {
            match approval(ApprovalRequest::RunCommand {
                command: command.into(),
                cwd: Some(cwd.into()),
                timeout_seconds: i32::try_from(timeout).ok(),
                always_key: pin.map(str::to_owned),
                reason: reason.map(str::to_owned),
            }) {
                ApprovalDecision::AcceptForSession => {
                    if let Some(pin) = pin {
                        approval_pins.lock().unwrap().push(pin.to_owned());
                    }
                    true
                }
                ApprovalDecision::Accept => true,
                _ => false,
            }
        })
    };
    let shell_request = request_command.clone();
    ctx.approve_shell = Some(Box::new(move |command, cwd, timeout, pin, reason| {
        shell_request(command, cwd, timeout, pin, Some(reason))
    }));
    ctx.approve_command =
        Box::new(move |command, cwd, timeout, pin| request_command(command, cwd, timeout, Some(pin), None));
    let approval = run.approval;
    let stopped = Arc::clone(&run.cancelled);
    let allowed = Mutex::new(s.mcp_allow_servers.clone());
    ctx.approve_mcp = Box::new(move |server, tool, args| {
        let stopped = Arc::clone(&stopped);
        approved(&move || stopped.load(Ordering::Relaxed), || {
            if allowed.lock().unwrap().iter().any(|id| id == server) {
                return true;
            }
            match approval(ApprovalRequest::McpTool {
                server_id: server.into(),
                tool: tool.into(),
                arguments: args.to_string(),
            }) {
                ApprovalDecision::Accept => true,
                ApprovalDecision::AcceptForSession => {
                    allowed.lock().unwrap().push(server.into());
                    true
                }
                _ => false,
            }
        })
    });
    let stopped = Arc::clone(&run.cancelled);
    ctx.cancelled = Box::new(move || stopped.load(Ordering::Relaxed));
    ctx.auto_approve_safe = s.auto_approve_safe_commands;
    ctx.codex_mode = codex_mode;
    ctx.trust_elevated = trust_elevated;
    ctx.auto_allow_provider = Box::new(move || pinned.lock().unwrap().clone());
    let trusted = s.trusted_commands.clone();
    ctx.trusted_commands_provider = Box::new(move || trusted.clone());
    (ctx, run.cancelled)
}

struct Replay {
    summary: Option<String>,
    folded: usize,
    partial: bool,
    prefix: Vec<Msg>,
    initial_len: usize,
}

impl Replay {
    fn retained<'a>(&self, tail: &'a [Msg], user_text: &str) -> std::borrow::Cow<'a, [Msg]> {
        if self.folded < self.initial_len {
            return std::borrow::Cow::Borrowed(tail);
        }
        let mut retained = Vec::with_capacity(tail.len() + 1);
        // Keep the active request verbatim in its original user role, ahead of tool results.
        retained.push(Msg::user(user_text));
        retained.extend_from_slice(tail);
        std::borrow::Cow::Owned(retained)
    }
}

struct Source<'a> {
    backend: &'a dyn Backend,
    choices: RequestChoices,
    system: String,
    replay: Mutex<Replay>,
    limits: baudet_store::ContextLimits,
    cancelled: Arc<AtomicBool>,
    compacting: &'a AtomicBool,
}

impl Source<'_> {
    fn compact(&self, replay: &mut Replay, history: &[Msg]) -> Result<Option<String>, String> {
        let remaining = &history[replay.folded..];
        if remaining.len() < 2 {
            return Err(baudet_core::error::CONTEXT_LIMIT_REASON.to_owned());
        }
        let mut plan = CompactionPlan::from(&self.limits);
        plan.keep_recent = plan.keep_recent.clamp(1, remaining.len() / 2);
        self.compacting.store(true, Ordering::Relaxed);
        let outcome = Compactor::fold(&plan, remaining, replay.summary.as_deref(), |text, max_tokens| {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            Ok(summarize(self.backend, self.choices.model.clone(), text, max_tokens, || {
                self.cancelled.load(Ordering::Relaxed)
            }))
        });
        self.compacting.store(false, Ordering::Relaxed);
        if self.cancelled.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let (summary, folded, reason) = match outcome? {
            CompactionOutcome::Compacted { summary, folded } => (summary, folded, None),
            CompactionOutcome::PartiallyCompacted { summary, folded, reason, .. } => (summary, folded, Some(reason)),
            CompactionOutcome::NothingToFold => return Err(baudet_core::error::CONTEXT_LIMIT_REASON.to_owned()),
            CompactionOutcome::OversizedTurn { .. } => {
                return Err("Automatic compaction ran out of room for the message and summary".into());
            }
            CompactionOutcome::SummaryRefused(reason) => return Err(format!("Automatic compaction failed: {reason}")),
        };
        replay.folded += folded;
        replay.partial |= reason.is_some();
        replay.prefix = history[..replay.folded]
            .iter()
            .enumerate()
            .filter(|(index, msg)| {
                *index < replay.initial_len
                    || (keep_tool_history_message(msg, history.get(index + 1))
                        && !baudet_agent::tool_loop::is_retry_nudge(msg))
            })
            .map(|(_, msg)| msg.clone())
            .collect();
        replay.summary = Some(summary);
        Ok(reason)
    }
}

impl TurnSource for Source<'_> {
    fn next_turn<'a>(&'a self, mut request: TurnRequest<'a>) -> TurnFuture<'a> {
        Box::pin(async move {
            let mut replay = self.replay.lock().unwrap();
            let auto = self.limits.strategy == ContextStrategy::AutoCompact;
            let tools = request.tools.map(serde_json::Value::to_string);
            let mut retried = false;
            let mut partial_reason: Option<String> = None;
            loop {
                if self.cancelled.load(Ordering::Relaxed) {
                    return failed("cancelled");
                }
                let active_request = &request.history[replay.initial_len - 1].content;
                let replay_history = replay.retained(&request.history[replay.folded..], active_request);
                let previous = request.previous_response_id.filter(|_| !auto);
                let (history, user_text) = baudet_tool::transcript::for_loop(
                    &replay_history,
                    self.limits.strategy,
                    self.limits.trim_budget(100),
                    previous.is_some(),
                    self.limits.keep_recent_messages,
                );
                let responses_input = if previous.is_some() {
                    let tail = baudet_tool::transcript::current_tail(&replay_history);
                    tail.iter().any(|msg| msg.native_call.is_some()).then(|| {
                        tail.iter()
                            .cloned()
                            .map(|mut msg| {
                                msg.content = baudet_tool::transcript::scrub(&msg.content);
                                msg
                            })
                            .collect()
                    })
                } else if history.iter().any(|msg| msg.native_call.is_some())
                    || replay_history.last().is_some_and(|msg| msg.native_call.is_some())
                {
                    let latest = Msg {
                        content: user_text.clone(),
                        ..replay_history.last().cloned().unwrap_or_else(|| Msg::user(""))
                    };
                    Some(history.iter().cloned().chain(std::iter::once(latest)).collect())
                } else {
                    None
                };
                let trimmed = history.len() + 1 < replay_history.len() && previous.is_none();
                let system = baudet_store::instructions(&self.system, replay.summary.as_deref(), trimmed);
                if !self.limits.strategy.trims_history() {
                    let chars = replay_history.iter().map(baudet_store::cost_chars).sum::<usize>()
                        + system.chars().count()
                        + tools.as_ref().map_or(0, |tools| tools.chars().count());
                    let tokens = chars.div_ceil(3) as u64;
                    let over = self.limits.over(tokens, self.limits.hard_ceiling());
                    if auto
                        && partial_reason.is_none()
                        && (over
                            || (request.history.len() - replay.folded > self.limits.keep_recent_messages.max(1)
                                && self.limits.over(tokens, self.limits.fold_ceiling())))
                    {
                        match self.compact(&mut replay, request.history) {
                            Ok(reason) => {
                                partial_reason = reason;
                                continue;
                            }
                            Err(error) => return failed(error),
                        }
                    }
                    if over {
                        if let Some(reason) = partial_reason {
                            return failed(format!(
                                "Request still exceeds the context budget after partial compaction: {reason}"
                            ));
                        }
                        return failed(baudet_core::error::CONTEXT_LIMIT_REASON);
                    }
                }

                let emitted = std::cell::Cell::new(false);
                let turn = receive_turn(
                    self.backend,
                    SendRequest {
                        turn_id: None,
                        system,
                        user_text,
                        history: history_events(&history),
                        responses_input,
                        previous_response_id: previous.map(str::to_owned),
                        tools: tools.clone(),
                        image: request.image.map(str::to_owned),
                        model: self.choices.model.clone(),
                        reasoning: self.choices.reasoning.clone(),
                        max_output_tokens: self.choices.max_output_tokens,
                        store: None,
                    },
                    || self.cancelled.load(Ordering::Relaxed),
                    &mut |delta| {
                        emitted.set(true);
                        (request.on_delta)(delta);
                    },
                    &mut |delta| {
                        emitted.set(true);
                        (request.on_reasoning)(delta);
                    },
                );
                let overflow = baudet_core::error::looks_like_context_overflow(turn.incomplete_reason.as_deref());
                if auto
                    && overflow
                    && !retried
                    && partial_reason.is_none()
                    && !emitted.get()
                    && turn.text.is_empty()
                    && request.history.len() - replay.folded > 1
                {
                    match self.compact(&mut replay, request.history) {
                        Ok(reason) => partial_reason = reason,
                        Err(error) => return failed(error),
                    }
                    retried = true;
                    continue;
                }
                return turn;
            }
        })
    }
}

struct Sink<'a> {
    app: &'a AppState,
    turn: String,
    cancelled: Arc<AtomicBool>,
    counter: AtomicUsize,
    reply: Mutex<Option<(String, String)>>,
    observe: Option<&'a TurnObserver<'a>>,
}

impl Sink<'_> {
    fn started(&self, item: Item) {
        let event = ThreadEvent::ItemStarted { thread_id: "th_1".into(), turn_id: self.turn.clone(), item };
        self.app.apply(&event);
        if let Some(observe) = self.observe {
            observe(ObservedTurn::Thread(&event));
        }
    }

    // Do not fold this display item into model history a second time.
    fn completed(&self, item: Item) {
        if let Some(observe) = self.observe {
            observe(ObservedTurn::Thread(&ThreadEvent::ItemCompleted {
                thread_id: "th_1".into(),
                turn_id: self.turn.clone(),
                item: item.clone(),
            }));
        }
        let mut active = self.app.sessions.active();
        let mut rows = self.app.rows.lock().unwrap();
        crate::Emitter::storing(&mut rows, &mut active.items, "th_1", &self.turn).completed(item);
    }

    fn delta(&self, id: &str, kind: ItemKind, delta: &str) {
        let event = ThreadEvent::ItemDelta {
            thread_id: "th_1".into(),
            turn_id: self.turn.clone(),
            item_id: id.into(),
            kind,
            delta: delta.into(),
        };
        self.app.apply(&event);
        if let Some(observe) = self.observe {
            observe(ObservedTurn::Thread(&event));
        }
    }
}

impl ItemSink for Sink<'_> {
    fn next_item_id(&self) -> String {
        format!("{}/tool/{}", self.turn, self.counter.fetch_add(1, Ordering::Relaxed))
    }
    fn steering_applied(&self, text: &str) {
        self.completed(Item::UserMessage(UserMessageItem {
            thumbnail: None,
            created_at_ms: None,
            item_id: self.next_item_id(),
            text: text.to_owned(),
            status: ItemStatus::Completed,
        }));
    }
    fn reply_started(&self) {
        let reply = self.next_item_id();
        let reasoning = self.next_item_id();
        *self.reply.lock().unwrap() = Some((reply, reasoning));
    }
    fn text_delta(&self, chunk: &str) {
        if let Some((id, _)) = self.reply.lock().unwrap().as_ref() {
            if self.app.rows.lock().unwrap().get(id).is_none() {
                self.started(Item::AgentMessage(AgentMessageItem {
                    created_at_ms: None,
                    item_id: id.clone(),
                    text: String::new(),
                    status: ItemStatus::InProgress,
                }));
            }
            self.delta(id, ItemKind::AgentMessage, chunk);
        }
    }
    fn reasoning_delta(&self, chunk: &str) {
        if let Some((_, id)) = self.reply.lock().unwrap().as_ref() {
            if self.app.rows.lock().unwrap().get(id).is_none() {
                self.started(Item::Reasoning(ReasoningItem {
                    item_id: id.clone(),
                    text: String::new(),
                    status: ItemStatus::InProgress,
                }));
            }
            self.delta(id, ItemKind::Reasoning, chunk);
        }
    }
    fn reply_completed(&self, text: &str) {
        if let Some((id, reasoning)) = self.reply.lock().unwrap().take() {
            let status =
                if self.cancelled.load(Ordering::Relaxed) { ItemStatus::Interrupted } else { ItemStatus::Completed };
            let thought = self.app.rows.lock().unwrap().get(&reasoning).cloned();
            if let Some(item) = thought {
                self.completed(item.with_status(status));
            }
            if !text.is_empty() {
                self.completed(Item::AgentMessage(AgentMessageItem {
                    created_at_ms: None,
                    item_id: id,
                    text: text.to_owned(),
                    status,
                }));
            }
        }
    }
    fn command_started(&self, item: CommandExecutionItem) {
        self.started(Item::CommandExecution(item));
    }
    fn command_output(&self, id: &str, chunk: &str) {
        self.delta(id, ItemKind::CommandExecution, chunk);
    }
    fn command_completed(&self, item: CommandExecutionItem) {
        let mut item = item;
        if self.cancelled.load(Ordering::Relaxed) && item.status == ItemStatus::Failed {
            item.status = ItemStatus::Interrupted;
        }
        self.completed(Item::CommandExecution(item));
    }
    fn file_change_started(&self, item: FileChangeItem) {
        self.started(Item::FileChange(item));
    }
    fn file_change_completed(&self, item: FileChangeItem) {
        self.completed(Item::FileChange(item));
    }
    fn tool_call_started(&self, item: ToolCallItem) {
        self.started(Item::ToolCall(item));
    }
    fn tool_call_completed(&self, item: ToolCallItem) {
        self.completed(Item::ToolCall(item));
    }
    fn image_completed(&self, item: ImageItem) {
        self.completed(Item::Image(item));
    }
}
