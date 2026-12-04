use crate::call_extractor::PromptedCallExtractor;
use crate::tool::{ToolCall, ToolContext, ToolRegistry, ToolResult, ToolRunner, Undo};
use crate::turn_source::{CallExtractor, TurnRequest, TurnSource};
use baudet_core::error::CONTEXT_LIMIT_REASON;
use baudet_core::item::{CommandExecutionItem, FileChangeItem, FileChangeKind, ItemKind, ItemStatus, ToolCallItem};
use baudet_core::msg::Msg;
use baudet_core::protocol::Turn;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{mpsc, Mutex};
use std::thread;

const MAX_PARALLEL_TOOL_CALLS: usize = 2;
const MAX_BLANK_TURNS: u32 = 2;
const MAX_ACTION_RETRIES: u32 = 2;

const MAX_OBSERVATION_CHARS: usize = 32_000;

const TRUNCATION_SKELETON: &str = "\n\n[... output truncated: keeping the first 0000 and last 0000 of 000000 characters; the full output stays in the transcript ...]\n\n";

pub const MAX_ITERATIONS_REASON: &str = "The model reached the tool iteration limit.";
pub const APPROVAL_DENIED_REASON: &str = "Tool execution stopped after the user declined approval.";
pub const STOPPED_REASON: &str = crate::execute_tool::STOPPED_OUTPUT;

/// A tool call that ends because the user stopped the turn reports this instead of a real result.
pub fn was_stopped(result: &ToolResult) -> bool {
    result.interrupted
}

/// The result a tool call reports when the user stopped the turn before it ran or while it ran.
fn stopped_result() -> ToolResult {
    ToolResult { interrupted: true, ..ToolResult::fail(STOPPED_REASON) }
}

pub const BLANK_NUDGE: &str = "Your previous turn returned neither an answer nor a tool call. If you intend to use a tool, emit the call now; otherwise reply with your final answer.";
const ACTION_NUDGE: &str = "Your previous tool call was invalid. If the tool is still needed, emit the call with valid arguments; otherwise give your answer.";
const CONTINUE_TURN: &str = "Continue the current request.";
pub const MISSING_COMPLETION: &str =
    "The model still did not produce a usable answer or tool call after automatic recovery.";
pub const FINAL_DONE: &str = "[[BAUDET_DONE]]";
pub const FINAL_BLOCKED: &str = "[[BAUDET_BLOCKED]]";
const FINAL_MARKERS: [&str; 2] = [FINAL_DONE, FINAL_BLOCKED];

pub fn is_retry_nudge(message: &Msg) -> bool {
    message.role == "user" && matches!(message.content.as_str(), BLANK_NUDGE | ACTION_NUDGE | CONTINUE_TURN)
}

struct ContextPolicy {
    ceiling: u64,
}

impl ContextPolicy {
    fn permits_request(&self, messages: &[Msg]) -> bool {
        self.ceiling == 0 || estimate_tokens_of(messages) <= self.ceiling
    }
}

struct IterationPolicy {
    max: u32,
    tool_rounds: u32,
}

impl IterationPolicy {
    fn limit_reached(&self, blank_retries: u32) -> bool {
        self.tool_rounds.saturating_add(blank_retries) >= self.max
    }
}

#[derive(Default)]
struct ReplyRetryPolicy {
    blank_retries: u32,
    action_retries: u32,
    answer_before_retry: Option<String>,
}

enum ReplyDecision {
    Accept,
    RetryAction,
    RetryBlank,
    MissingCompletion,
}

impl ReplyRetryPolicy {
    fn evaluate(
        &mut self,
        turn: &Turn,
        explicit_completion: bool,
        final_answer: bool,
        action_pending: bool,
    ) -> ReplyDecision {
        if turn.incomplete_reason.is_some() || (final_answer && !action_pending) {
            return ReplyDecision::Accept;
        }
        if explicit_completion && action_pending {
            if self.action_retries >= MAX_ACTION_RETRIES {
                return ReplyDecision::MissingCompletion;
            }
            self.action_retries += 1;
            return ReplyDecision::RetryAction;
        }
        if is_blankish(&turn.text) && self.blank_retries < MAX_BLANK_TURNS {
            self.blank_retries += 1;
            return ReplyDecision::RetryBlank;
        }
        if explicit_completion && is_blankish(&turn.text) {
            return ReplyDecision::MissingCompletion;
        }
        ReplyDecision::Accept
    }
}

fn needs_action_retry(turn: &Turn) -> bool {
    turn.final_event.as_deref() == Some("tool_calls")
        || turn.text.lines().any(|line| line.trim() == "```baudet-tool")
        || turn.end_turn == Some(false)
}

#[derive(Default)]
struct RepeatedCallPolicy {
    previous: Option<ToolCall>,
    consecutive: u8,
}

impl RepeatedCallPolicy {
    fn allowed_prefix(&mut self, calls: &[ToolCall]) -> usize {
        for (index, call) in calls.iter().enumerate() {
            if self
                .previous
                .as_ref()
                .is_some_and(|previous| previous.tool == call.tool && previous.arguments == call.arguments)
            {
                self.consecutive += 1;
                if self.consecutive == 3 {
                    return index;
                }
            } else {
                self.previous = Some(call.clone());
                self.consecutive = 1;
            }
        }
        calls.len()
    }
}

fn strip_final_marker(text: &mut String) -> bool {
    let Some((answer, marker)) = text.trim_end().rsplit_once('\n') else {
        if FINAL_MARKERS.contains(&text.trim()) {
            text.clear();
        }
        return false;
    };
    if !FINAL_MARKERS.contains(&marker.trim()) {
        return false;
    }
    let answer = answer.trim_end();
    let valid = !is_blankish(answer);
    text.truncate(answer.len());
    valid
}

// A marker can cross stream chunks. Hold only the suffix that could start one.
pub fn filter_completion_delta(chunk: &str, pending: &mut String) -> String {
    pending.push_str(chunk);
    for marker in FINAL_MARKERS {
        if pending.contains(marker) {
            *pending = pending.replace(marker, "");
        }
    }
    let keep = FINAL_MARKERS
        .iter()
        .map(|marker| (1..marker.len()).rev().find(|&length| pending.ends_with(&marker[..length])).unwrap_or(0))
        .max()
        .unwrap_or(0);
    let rest = pending.split_off(pending.len() - keep);
    std::mem::replace(pending, rest)
}

pub fn hide_completion_markers(text: &mut String) {
    let trailing = FINAL_MARKERS.iter().any(|marker| text.trim_end().ends_with(marker));
    for marker in FINAL_MARKERS {
        if text.contains(marker) {
            *text = text.replace(marker, "");
        }
    }
    if trailing {
        text.truncate(text.trim_end().len());
    }
}

fn is_blankish(text: &str) -> bool {
    text.chars().all(|c| c.is_whitespace() || c == '.' || c == '\u{2026}')
}

pub fn cap_model_text(text: &str, max_chars: usize) -> String {
    let chars = text.chars().count();
    if max_chars == 0 || chars <= max_chars {
        return text.to_string();
    }
    let budget = max_chars.saturating_sub(TRUNCATION_SKELETON.chars().count());
    let head = budget * 3 / 5;
    let tail = budget - head;
    let head_bytes = text.char_indices().nth(head).map(|(i, _)| i).unwrap_or(text.len());
    let tail_bytes = text.char_indices().nth(chars - tail).map(|(i, _)| i).unwrap_or(text.len());
    let marker = format!(
        "\n\n[... output truncated: keeping the first {head} and last {tail} of {chars} characters; the full output stays in the transcript ...]\n\n"
    );
    format!("{}{}{}", &text[..head_bytes], marker, &text[tail_bytes..])
}

fn estimate_tokens_of(messages: &[Msg]) -> u64 {
    messages.iter().map(|msg| baudet_store::cost_chars(msg) as u64).sum::<u64>() / 3
}

fn detail_of(arguments: &Value) -> String {
    ["file", "command"]
        .iter()
        .filter_map(|key| arguments.get(*key).and_then(Value::as_str))
        .next()
        .unwrap_or_default()
        .to_string()
}

fn timeout_of(arguments: &Value) -> Option<i32> {
    match arguments.get("timeout_seconds")? {
        Value::Number(number) => number.as_i64().and_then(|v| i32::try_from(v).ok()),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn observation(call: &ToolCall, result: &ToolResult) -> String {
    let mut text = String::from("Tool observation");
    if let Some(id) = &call.call_id {
        text.push_str(" for call ");
        text.push_str(id);
    }
    text.push_str(": `");
    text.push_str(&call.tool);
    text.push('`');
    text.push_str(if result.ok { " succeeded (ok=true): " } else { " failed (ok=false): " });
    text.push_str(&result.output);
    if !result.ok && !result.retry_after_guidance {
        text.push_str(" Do not send the same call again unchanged; correct it or answer.");
    }
    if let Some(diff) = &result.diff {
        let fence = "\u{60}\u{60}\u{60}";
        text.push('\n');
        text.push_str(fence);
        text.push_str("diff\n");
        text.push_str(diff);
        text.push('\n');
        text.push_str(fence);
    }
    cap_model_text(&text, MAX_OBSERVATION_CHARS)
}

pub trait ItemSink: Send + Sync {
    // Images are display data. Only their text description enters model history.
    fn image_completed(&self, _item: baudet_core::ImageItem) {}
    fn next_item_id(&self) -> String;
    fn steering_applied(&self, _text: &str) {}
    fn reply_started(&self) {}
    fn reply_completed(&self, _text: &str) {}
    fn text_delta(&self, _chunk: &str) {}
    fn reasoning_delta(&self, _chunk: &str) {}
    fn command_output(&self, _id: &str, _chunk: &str) {}
    fn command_completed(&self, _item: CommandExecutionItem) {}
    fn file_change_completed(&self, _item: FileChangeItem) {}
    fn tool_call_completed(&self, _item: ToolCallItem) {}

    fn command_started(&self, _item: CommandExecutionItem) {}
    fn file_change_started(&self, _item: FileChangeItem) {}
    fn tool_call_started(&self, _item: ToolCallItem) {}
}

fn started_command_card(
    item_id: String,
    call: &ToolCall,
    codex_mode: bool,
    trust_elevated: bool,
) -> CommandExecutionItem {
    CommandExecutionItem {
        codex_mode,
        trust_elevated,
        item_id,
        command: call.arg_str("command").unwrap_or_default().to_string(),
        cwd: None,
        timeout_seconds: timeout_of(&call.arguments),
        status: ItemStatus::InProgress,
        exit_code: None,
        timed_out: false,
        duration_ms: 0,
        output: String::new(),
        approval: None,
    }
}

fn started_file_change_card(item_id: String, call: &ToolCall) -> FileChangeItem {
    FileChangeItem {
        item_id,
        path: call.arg_str("file").unwrap_or_default().to_string(),
        change: FileChangeKind::Update,
        status: ItemStatus::InProgress,
        diff: None,
        additions: 0,
        deletions: 0,
    }
}

fn started_tool_call_card(item_id: String, call: &ToolCall) -> ToolCallItem {
    ToolCallItem {
        item_id,
        tool: call.tool.clone(),
        detail: detail_of(&call.arguments),
        status: ItemStatus::InProgress,
        ok: false,
        output: String::new(),
    }
}

fn command_card(
    item_id: String,
    call: &ToolCall,
    result: &ToolResult,
    codex_mode: bool,
    trust_elevated: bool,
) -> CommandExecutionItem {
    CommandExecutionItem {
        codex_mode,
        trust_elevated,
        item_id,
        command: call.arg_str("command").unwrap_or_default().to_string(),
        cwd: result.cwd.clone(),
        timeout_seconds: timeout_of(&call.arguments),
        status: if result.ok { ItemStatus::Completed } else { ItemStatus::Failed },
        exit_code: result.exit_code,
        timed_out: result.timed_out,
        duration_ms: result.duration_ms as i64,
        output: result.output.clone(),
        approval: None,
    }
}

fn file_change_card(item_id: String, call: &ToolCall, result: &ToolResult) -> FileChangeItem {
    let stats = baudet_core::item::DiffStats::of(result.diff.as_deref());
    FileChangeItem {
        item_id,
        path: call.arg_str("file").unwrap_or_default().to_string(),
        change: FileChangeKind::Update,
        status: if result.ok { ItemStatus::Completed } else { ItemStatus::Failed },
        diff: result.diff.clone(),
        additions: stats.additions,
        deletions: stats.deletions,
    }
}

fn tool_call_card(item_id: String, call: &ToolCall, result: &ToolResult) -> ToolCallItem {
    ToolCallItem {
        item_id,
        tool: call.tool.clone(),
        detail: detail_of(&call.arguments),
        status: if result.ok { ItemStatus::Completed } else { ItemStatus::Failed },
        ok: result.ok,
        output: result.output.clone(),
    }
}

pub struct NullSink;

impl ItemSink for NullSink {
    fn next_item_id(&self) -> String {
        String::new()
    }
}

#[derive(Debug)]
pub struct ToolStep {
    pub assistant_text: String,
    pub calls: Vec<ToolCall>,
    pub results: Vec<ToolResult>,
}

pub enum LoopOutcome {
    Completed {
        final_text: String,
        final_turn: Box<Turn>,
        response_id: Option<String>,
        steps: Vec<ToolStep>,
        messages: Vec<Msg>,
        undos: Vec<Undo>,
        cap_reached: bool,
    },
    CapReached {
        response_id: Option<String>,
        steps: Vec<ToolStep>,
        messages: Vec<Msg>,
        undos: Vec<Undo>,
        incomplete_reason: String,
    },
}

impl std::fmt::Debug for LoopOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoopOutcome::Completed { final_text, response_id, steps, messages, undos, cap_reached, .. } => f
                .debug_struct("Completed")
                .field("final_text", final_text)
                .field("response_id", response_id)
                .field("steps", steps)
                .field("messages", messages)
                .field("undos", &undos.len())
                .field("cap_reached", cap_reached)
                .finish(),
            LoopOutcome::CapReached { response_id, steps, messages, undos, incomplete_reason } => f
                .debug_struct("CapReached")
                .field("response_id", response_id)
                .field("steps", steps)
                .field("messages", messages)
                .field("undos", &undos.len())
                .field("incomplete_reason", incomplete_reason)
                .finish(),
        }
    }
}

impl LoopOutcome {
    pub fn messages(&self) -> &[Msg] {
        match self {
            LoopOutcome::Completed { messages, .. } | LoopOutcome::CapReached { messages, .. } => messages,
        }
    }

    pub fn undos(&self) -> &[Undo] {
        match self {
            LoopOutcome::Completed { undos, .. } | LoopOutcome::CapReached { undos, .. } => undos,
        }
    }

    pub fn response_id(&self) -> Option<&str> {
        match self {
            LoopOutcome::Completed { response_id, .. } | LoopOutcome::CapReached { response_id, .. } => {
                response_id.as_deref()
            }
        }
    }
}

fn prompt_tokens_of(turn: &Turn) -> Option<u64> {
    turn.usage.as_ref().and_then(|usage| usage.prompt).map(|prompt| prompt as u64)
}

pub struct LoopRun<'a> {
    pub history: &'a [Msg],
    pub ctx: &'a ToolContext,
    pub previous_response_id: Option<&'a str>,
    pub image: Option<&'a str>,
    pub on_delta: Box<dyn FnMut(&str) + Send + 'a>,
    pub on_reasoning: Box<dyn FnMut(&str) + Send + 'a>,
    pub on_message: Box<dyn FnMut(&Msg) + Send + 'a>,
    pub sink: &'a dyn ItemSink,
}

fn boxed<'a, F>(f: F) -> Box<dyn FnMut(&str) + Send + 'a>
where
    F: FnMut(&str) + Send + 'a,
{
    Box::new(f)
}

// Its borrowed context stays inside scoped workers.
struct SharedContext<'a>(&'a ToolContext);

// Parallel calls must leave callbacks untouched. Only tools that declare themselves safe to run in parallel enter this path.
unsafe impl Send for SharedContext<'_> {}
unsafe impl Sync for SharedContext<'_> {}

type CallGuidance<'a> = dyn Fn(&[ToolCall]) -> Vec<Option<String>> + 'a;

pub struct ToolLoop<'a> {
    turn_source: &'a dyn TurnSource,
    registry: &'a ToolRegistry,
    extractor: &'a dyn CallExtractor,
    runner: ToolRunner<'a>,
    pub max_iterations: u32,
    pub chain_response_id: bool,
    pub context_ceiling: u64,
    require_completion: bool,
    steering: Option<&'a Mutex<VecDeque<String>>>,
    call_guidance: Option<&'a CallGuidance<'a>>,
}

impl<'a> ToolLoop<'a> {
    pub fn new(turn_source: &'a dyn TurnSource, registry: &'a ToolRegistry, max_iterations: u32) -> ToolLoop<'a> {
        ToolLoop::with_extractor(turn_source, registry, &PromptedCallExtractor, max_iterations)
    }

    pub fn with_extractor(
        turn_source: &'a dyn TurnSource,
        registry: &'a ToolRegistry,
        extractor: &'a dyn CallExtractor,
        max_iterations: u32,
    ) -> ToolLoop<'a> {
        ToolLoop {
            turn_source,
            registry,
            extractor,
            runner: ToolRunner::new(registry),
            max_iterations: max_iterations.max(1),
            chain_response_id: false,
            context_ceiling: 0,
            require_completion: false,
            steering: None,
            call_guidance: None,
        }
    }

    pub fn chain_response_id(mut self, on: bool) -> ToolLoop<'a> {
        self.chain_response_id = on;
        self
    }

    pub fn context_ceiling(mut self, ceiling: u64) -> ToolLoop<'a> {
        self.context_ceiling = ceiling;
        self
    }

    pub fn require_completion(mut self, enabled: bool) -> Self {
        self.require_completion = enabled;
        self
    }

    pub fn with_steering(mut self, steering: Option<&'a Mutex<VecDeque<String>>>) -> Self {
        self.steering = steering;
        self
    }

    pub fn with_call_guidance(mut self, guidance: &'a CallGuidance<'a>) -> Self {
        self.call_guidance = Some(guidance);
        self
    }

    fn apply_steering(
        &self,
        run: &mut LoopRun<'_>,
        msgs: &mut Vec<Msg>,
        added: &mut Vec<Msg>,
        context: &ContextPolicy,
    ) -> bool {
        let Some(queue) = self.steering else { return false };
        let mut queue = queue.lock().unwrap();
        if queue.is_empty() {
            return false;
        }
        let message = Msg::user(queue.iter().map(String::as_str).collect::<Vec<_>>().join("\n\n"));
        let retry = msgs.last().is_some_and(is_retry_nudge).then(|| msgs.pop().unwrap());
        msgs.push(message);
        if !context.permits_request(msgs) {
            msgs.pop();
            msgs.extend(retry);
            return false;
        }
        queue.clear();
        drop(queue);

        let message = msgs.last().unwrap();
        run.sink.steering_applied(&message.content);
        (run.on_message)(message);
        added.push(message.clone());
        true
    }

    pub async fn run(&self, run: &mut LoopRun<'_>) -> LoopOutcome {
        let mut msgs: Vec<Msg> = run.history.to_vec();
        let mut added: Vec<Msg> = Vec::new();
        let mut steps: Vec<ToolStep> = Vec::new();
        let mut undos: Vec<Undo> = Vec::new();
        let mut prev = if self.chain_response_id { run.previous_response_id.map(str::to_string) } else { None };
        let tools: Option<Value> = if self.registry.is_empty() { None } else { Some(self.registry.definitions()) };
        let mut pending_image = run.image;
        let context = ContextPolicy { ceiling: self.context_ceiling };
        let mut iterations = IterationPolicy { max: self.max_iterations, tool_rounds: 0 };
        let mut retry = ReplyRetryPolicy::default();
        let mut repeated_calls = RepeatedCallPolicy::default();
        let explicit_completion = self.require_completion && tools.is_some();
        let mut started = false;
        let mut approval_denied = false;

        loop {
            if !context.permits_request(&msgs) {
                return LoopOutcome::CapReached {
                    response_id: prev,
                    steps,
                    messages: added,
                    undos,
                    incomplete_reason: CONTEXT_LIMIT_REASON.to_string(),
                };
            }
            if iterations.limit_reached(retry.blank_retries) {
                break;
            }
            if started && self.apply_steering(run, &mut msgs, &mut added, &context) {
                retry = ReplyRetryPolicy::default();
                approval_denied = false;
                repeated_calls = RepeatedCallPolicy::default();
            }
            started = true;
            // Buffer recovery replies so repeated announcements are not shown.
            let original_answer = retry.answer_before_retry.take();
            if original_answer.is_none() {
                run.sink.reply_started();
            }
            let mut turn =
                self.ask(run, &mut prev, &msgs, tools.as_ref(), &mut pending_image, original_answer.is_none()).await;
            let final_answer = explicit_completion && strip_final_marker(&mut turn.text);
            if self.chain_response_id && turn.response_id.is_some() {
                prev = turn.response_id.clone();
            }
            let mut calls = if turn.incomplete_reason.is_none() {
                self.extractor.extract(&turn, self.registry)
            } else {
                Vec::new()
            };
            hide_completion_markers(&mut turn.text);
            hide_completion_markers(&mut turn.reasoning);
            if original_answer.is_none() {
                run.sink.reply_completed(&turn.text);
            }

            if approval_denied && (!calls.is_empty() || needs_action_retry(&turn)) {
                return LoopOutcome::CapReached {
                    response_id: prev,
                    steps,
                    messages: added,
                    undos,
                    incomplete_reason: APPROVAL_DENIED_REASON.to_owned(),
                };
            }

            if calls.is_empty() {
                let buffered = original_answer.is_some();
                match retry.evaluate(&turn, explicit_completion, final_answer, needs_action_retry(&turn)) {
                    ReplyDecision::RetryAction => {
                        if original_answer.is_none() && !is_blankish(&turn.text) {
                            self.add_assistant(run, &mut msgs, &mut added, &turn);
                        } else if !is_blankish(&turn.text) {
                            msgs.push(Msg::assistant(&turn.text));
                        }
                        retry.answer_before_retry = Some(original_answer.unwrap_or(turn.text));
                        msgs.push(Msg::user(if turn.end_turn == Some(false) { CONTINUE_TURN } else { ACTION_NUDGE }));
                        continue;
                    }
                    ReplyDecision::RetryBlank => {
                        retry.answer_before_retry = original_answer;
                        msgs.push(Msg::user(BLANK_NUDGE));
                        continue;
                    }
                    ReplyDecision::MissingCompletion => turn.incomplete_reason = Some(MISSING_COMPLETION.to_owned()),
                    ReplyDecision::Accept => {}
                }
                if let Some(answer) = original_answer.filter(|_| {
                    turn.incomplete_reason.is_some() && (needs_action_retry(&turn) || is_blankish(&turn.text))
                }) {
                    turn.text = answer;
                    turn.reasoning.clear();
                } else {
                    if buffered {
                        Self::publish_buffered_reply(run, &turn);
                    }
                    self.add_assistant(run, &mut msgs, &mut added, &turn);
                }
                steps.push(ToolStep { assistant_text: turn.text.clone(), calls: Vec::new(), results: Vec::new() });
                return LoopOutcome::Completed {
                    final_text: turn.text.clone(),
                    final_turn: Box::new(turn.clone()),
                    response_id: turn.response_id.clone(),
                    steps,
                    messages: added,
                    undos,
                    cap_reached: iterations.limit_reached(0),
                };
            }

            if original_answer.is_some() {
                Self::publish_buffered_reply(run, &turn);
            }
            retry = ReplyRetryPolicy::default();
            self.add_assistant(run, &mut msgs, &mut added, &turn);
            let allowed = repeated_calls.allowed_prefix(&calls);
            let blocked_tool = calls.get(allowed).map(|call| call.tool.clone());
            calls.truncate(allowed);
            let mut stopped = false;
            if !calls.is_empty() {
                let results = self.run_calls(run, &calls, &mut msgs, &mut added, &mut undos).await;
                approval_denied = results.iter().any(|result| result.approval_denied);
                stopped = results.iter().any(was_stopped);
                if results.iter().any(|result| result.retry_after_guidance) {
                    repeated_calls = RepeatedCallPolicy::default();
                }
                steps.push(ToolStep { assistant_text: turn.text, calls, results });
            }
            if stopped {
                return LoopOutcome::CapReached {
                    response_id: prev,
                    steps,
                    messages: added,
                    undos,
                    incomplete_reason: STOPPED_REASON.to_owned(),
                };
            }
            if let Some(tool) = blocked_tool {
                return LoopOutcome::CapReached {
                    response_id: prev,
                    steps,
                    messages: added,
                    undos,
                    incomplete_reason: format!(
                        "The model requested the same {tool} call three times in a row. Give Baudet a new instruction to continue."
                    ),
                };
            }
            iterations.tool_rounds += 1;
        }

        if started {
            approval_denied &= !self.apply_steering(run, &mut msgs, &mut added, &context);
        }
        run.sink.reply_started();
        let mut settle = self.ask(run, &mut prev, &msgs, tools.as_ref(), &mut pending_image, true).await;
        let final_answer = explicit_completion && strip_final_marker(&mut settle.text);
        let no_tool_calls =
            settle.incomplete_reason.is_some() || self.extractor.extract(&settle, self.registry).is_empty();
        hide_completion_markers(&mut settle.text);
        hide_completion_markers(&mut settle.reasoning);
        run.sink.reply_completed(&settle.text);
        if self.chain_response_id && settle.response_id.is_some() {
            prev = settle.response_id.clone();
        }
        self.add_assistant(run, &mut msgs, &mut added, &settle);
        if no_tool_calls {
            if explicit_completion
                && settle.incomplete_reason.is_none()
                && (needs_action_retry(&settle) || (!final_answer && is_blankish(&settle.text)))
            {
                settle.incomplete_reason =
                    Some(if approval_denied { APPROVAL_DENIED_REASON } else { MAX_ITERATIONS_REASON }.to_owned());
            }
            steps.push(ToolStep { assistant_text: settle.text.clone(), calls: Vec::new(), results: Vec::new() });
            return LoopOutcome::Completed {
                final_text: settle.text.clone(),
                final_turn: Box::new(settle.clone()),
                response_id: settle.response_id.clone(),
                steps,
                messages: added,
                undos,
                cap_reached: true,
            };
        }
        LoopOutcome::CapReached {
            response_id: prev,
            steps,
            messages: added,
            undos,
            incomplete_reason: if approval_denied { APPROVAL_DENIED_REASON } else { MAX_ITERATIONS_REASON }.to_owned(),
        }
    }

    fn publish_buffered_reply(run: &mut LoopRun<'_>, turn: &Turn) {
        run.sink.reply_started();
        if !turn.reasoning.is_empty() {
            run.sink.reasoning_delta(&turn.reasoning);
            (run.on_reasoning)(&turn.reasoning);
        }
        if !turn.text.is_empty() {
            run.sink.text_delta(&turn.text);
            (run.on_delta)(&turn.text);
        }
        run.sink.reply_completed(&turn.text);
    }

    async fn ask<'r>(
        &self,
        run: &'r mut LoopRun<'_>,
        prev: &'r mut Option<String>,
        msgs: &'r [Msg],
        tools: Option<&'r Value>,
        pending_image: &'r mut Option<&'a str>,
        publish_reply: bool,
    ) -> Turn {
        let sink = run.sink;
        let on_delta = &mut *run.on_delta;
        let on_reasoning = &mut *run.on_reasoning;
        let mut pending_marker = String::new();
        let mut pending_reasoning = String::new();
        let request = TurnRequest {
            history: msgs,
            previous_response_id: prev.as_deref(),
            tools,
            on_delta: boxed(|chunk: &str| {
                if publish_reply {
                    let visible = filter_completion_delta(chunk, &mut pending_marker);
                    if !visible.is_empty() {
                        sink.text_delta(&visible);
                        on_delta(&visible);
                    }
                }
            }),
            on_reasoning: boxed(|chunk: &str| {
                if publish_reply {
                    let visible = filter_completion_delta(chunk, &mut pending_reasoning);
                    if !visible.is_empty() {
                        sink.reasoning_delta(&visible);
                        on_reasoning(&visible);
                    }
                }
            }),
            image: pending_image.take(),
        };
        let turn = self.turn_source.next_turn(request).await;
        if !pending_marker.is_empty() {
            sink.text_delta(&pending_marker);
            on_delta(&pending_marker);
        }
        if !pending_reasoning.is_empty() {
            sink.reasoning_delta(&pending_reasoning);
            on_reasoning(&pending_reasoning);
        }
        if self.chain_response_id && turn.response_id.is_some() {
            *prev = turn.response_id.clone();
        }
        turn
    }

    async fn run_calls(
        &self,
        run: &mut LoopRun<'_>,
        calls: &[ToolCall],
        msgs: &mut Vec<Msg>,
        added: &mut Vec<Msg>,
        undos: &mut Vec<Undo>,
    ) -> Vec<ToolResult> {
        let guidance = self.call_guidance.map(|prepare| prepare(calls));
        let parallel = !guidance.as_ref().is_some_and(|entries| entries.iter().any(Option::is_some))
            && calls.len() > 1
            && calls.iter().all(|call| {
                call.arguments.is_object()
                    && self.registry.get(&call.tool).is_some_and(|tool| tool.can_run_parallel(&call.arguments, run.ctx))
            });
        if parallel {
            return self.run_calls_in_parallel(run, calls, msgs, added, undos).await;
        }
        let mut results = Vec::with_capacity(calls.len());
        let mut approval_denied = false;
        for (index, call) in calls.iter().enumerate() {
            let item_id = self.announce(run, call);
            let note = guidance.as_ref().and_then(|entries| entries.get(index)).and_then(Option::as_deref);
            let mut result = if run.ctx.cancelled() {
                stopped_result()
            } else if approval_denied {
                ToolResult::fail("Tool call skipped because the user declined approval for an earlier call.")
            } else if let Some(note) = note.filter(|_| call.tool == "edit_file") {
                ToolResult {
                    retry_after_guidance: true,
                    ..ToolResult::fail(format!(
                        "Edit paused. Read these project instructions, then submit the edit again.\n{note}"
                    ))
                }
            } else {
                let mut result =
                    self.runner.run_streaming(call, run.ctx, &|chunk| run.sink.command_output(&item_id, chunk));
                if let Some(note) = note {
                    result.output = format!("{note}\n\n{}", result.output);
                }
                result
            };
            approval_denied |= result.approval_denied;
            self.report(run, call, &result, item_id);
            if let Some(undo) = result.undo.take() {
                undos.push(undo);
            }
            self.add_observation(run, msgs, added, call, &result);
            results.push(result);
        }
        results
    }

    async fn run_calls_in_parallel(
        &self,
        run: &mut LoopRun<'_>,
        calls: &[ToolCall],
        msgs: &mut Vec<Msg>,
        added: &mut Vec<Msg>,
        undos: &mut Vec<Undo>,
    ) -> Vec<ToolResult> {
        let runner = &self.runner;
        let ctx = SharedContext(run.ctx);
        let (sender, receiver) = mpsc::channel::<(usize, ToolResult)>();
        let mut slots: Vec<Option<ToolResult>> = (0..calls.len()).map(|_| None).collect();

        let sink = run.sink;
        let has_shell = calls.iter().any(|call| {
            self.registry.get(&call.tool).is_some_and(|tool| tool.item_kind() == ItemKind::CommandExecution)
        });
        let item_ids = has_shell.then(|| calls.iter().map(|call| self.announce(run, call)).collect::<Vec<_>>());

        thread::scope(|scope| {
            let item_ids = &item_ids;
            let spawn = |slot: usize, sender: mpsc::Sender<(usize, ToolResult)>| {
                let call = &calls[slot];
                let ctx = &ctx;
                scope.spawn(move || {
                    let mut result = runner.run_streaming(call, ctx.0, &|chunk| {
                        if let Some(ids) = item_ids {
                            sink.command_output(&ids[slot], chunk);
                        }
                    });
                    let undo = result.undo.take();
                    debug_assert!(undo.is_none(), "een paralelle call schrijft niets en heeft dus geen handgreep");
                    let _ = sender.send((slot, result));
                });
            };

            let mut next = calls.len().min(MAX_PARALLEL_TOOL_CALLS);
            for slot in 0..next {
                spawn(slot, sender.clone());
            }
            for _ in 0..calls.len() {
                let Ok((slot, result)) = receiver.recv() else { break };
                slots[slot] = Some(result);
                if next < calls.len() {
                    spawn(next, sender.clone());
                    next += 1;
                }
            }
        });

        let mut ordered = Vec::with_capacity(calls.len());
        for (index, call) in calls.iter().enumerate() {
            let mut result = slots[index]
                .take()
                .unwrap_or_else(|| ToolResult::fail(format!("tool `{}` produced no result", call.tool)));
            let item_id = item_ids.as_ref().map_or_else(|| self.announce(run, call), |ids| ids[index].clone());
            self.report(run, call, &result, item_id);
            if let Some(undo) = result.undo.take() {
                undos.push(undo);
            }
            self.add_observation(run, msgs, added, call, &result);
            ordered.push(result);
        }
        ordered
    }

    fn uses_codex_mode(&self, run: &LoopRun<'_>, call: &ToolCall) -> bool {
        self.registry.get(&call.tool).is_some_and(|tool| tool.uses_codex_mode(&call.arguments, run.ctx))
    }

    fn trusted_elevated(&self, run: &LoopRun<'_>, call: &ToolCall) -> bool {
        run.ctx.trust_elevated && self.uses_codex_mode(run, call)
    }

    fn announce(&self, run: &LoopRun<'_>, call: &ToolCall) -> String {
        let sink = run.sink;
        let id = sink.next_item_id();
        match self.registry.get(&call.tool).map(|tool| tool.item_kind()).unwrap_or(ItemKind::ToolCall) {
            ItemKind::CommandExecution => sink.command_started(started_command_card(
                id.clone(),
                call,
                self.uses_codex_mode(run, call),
                self.trusted_elevated(run, call),
            )),
            ItemKind::FileChange => sink.file_change_started(started_file_change_card(id.clone(), call)),
            _ => sink.tool_call_started(started_tool_call_card(id.clone(), call)),
        }
        id
    }

    fn report(&self, run: &LoopRun<'_>, call: &ToolCall, result: &ToolResult, item_id: String) {
        let sink = run.sink;
        let id = item_id;
        match self.registry.get(&call.tool).map(|tool| tool.item_kind()).unwrap_or(ItemKind::ToolCall) {
            ItemKind::CommandExecution => sink.command_completed(command_card(
                id,
                call,
                result,
                self.uses_codex_mode(run, call),
                self.trusted_elevated(run, call),
            )),
            ItemKind::FileChange => sink.file_change_completed(file_change_card(id, call, result)),
            _ => sink.tool_call_completed(tool_call_card(id, call, result)),
        }
        for image in &result.images {
            sink.image_completed(baudet_core::ImageItem { item_id: sink.next_item_id(), ..image.clone() });
        }
    }

    fn add_assistant(&self, run: &mut LoopRun<'_>, msgs: &mut Vec<Msg>, added: &mut Vec<Msg>, turn: &Turn) {
        let msg = Msg {
            role: "assistant".to_string(),
            content: turn.text.clone(),
            response_id: turn.response_id.clone(),
            prompt_tokens: prompt_tokens_of(turn),
            native_call: None,
        };
        msgs.push(msg.clone());
        added.push(msg.clone());
        (run.on_message)(&msg);
    }

    fn add_observation(
        &self,
        run: &mut LoopRun<'_>,
        msgs: &mut Vec<Msg>,
        added: &mut Vec<Msg>,
        call: &ToolCall,
        result: &ToolResult,
    ) {
        let msg = Msg { native_call: call.native_call.clone(), ..Msg::user(observation(call, result)) };
        msgs.push(msg.clone());
        added.push(msg.clone());
        (run.on_message)(&msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::Tool;
    use crate::turn_source::TurnFuture;
    use baudet_core::protocol::FunctionCall;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const CAP: usize = MAX_OBSERVATION_CHARS;

    fn call(tool: &str, arguments: &Value, id: Option<&str>) -> ToolCall {
        ToolCall {
            tool: tool.to_string(),
            arguments: arguments.clone(),
            call_id: id.map(str::to_string),
            native_call: None,
        }
    }

    #[test]
    fn an_observation_names_the_call_and_its_verdict() {
        let text =
            observation(&call("read_file", &json!({"file": "a.txt"}), Some("call_7")), &ToolResult::ok("inhoud"));
        assert!(text.contains("for call call_7"), "{text}");
        assert!(text.contains(": `read_file`"), "{text}");
        assert!(text.contains(" succeeded (ok=true): inhoud"), "{text}");
        assert!(!text.contains("ok=false"), "{text}");
        assert!(!text.contains("Do not send the same call again"), "een geslaagde call hoeft niet te corrigeren");
    }

    #[test]
    fn a_failed_observation_tells_the_model_not_to_repeat() {
        let text = observation(&call("execute", &json!({"command": "false"}), None), &ToolResult::fail("exit code: 1"));
        assert!(text.contains(" failed (ok=false): exit code: 1"), "{text}");
        assert!(text.contains("Do not send the same call again unchanged; correct it or answer."), "{text}");
        assert!(!text.contains("for call "), "{text}");
    }

    #[test]
    fn an_observation_carries_its_diff_in_a_fence() {
        let mut result = ToolResult::ok("g written");
        result.diff = Some("--- a\n+++ b\n+line".to_string());
        let text = observation(&call("edit_file", &json!({"file": "g"}), Some("c1")), &result);
        let fence = "\u{60}\u{60}\u{60}";
        assert!(text.contains(&format!("\n{fence}diff\n--- a\n+++ b\n+line\n{fence}")), "{text}");
    }

    #[test]
    fn text_under_the_cap_comes_back_unchanged() {
        let text = "een regel\nmet\nmeerdere regels";
        assert_eq!(cap_model_text(text, CAP), text);
        assert_eq!(cap_model_text("", CAP), "");
    }

    #[test]
    fn a_capped_observation_stays_within_the_cap_plus_the_marker_digits() {
        let huge = "x".repeat(CAP * 3);
        let capped = cap_model_text(&huge, CAP);
        let width = capped.chars().count() - CAP;
        assert!(width <= 14, "ouder dan het plafond met {width} tekens");
        assert!(capped.contains("output truncated"), "{capped}");
        assert!(capped.starts_with('x') && capped.ends_with('x'));
        assert!(capped.chars().count() < huge.chars().count());
    }

    #[test]
    fn capping_never_splits_a_character() {
        let text = "é".repeat(CAP * 3);
        let capped = cap_model_text(&text, CAP);
        assert!(capped.chars().all(|c| c == 'é' || c.is_ascii()), "geen vervangingstekens");
        assert!(!capped.contains('\u{fffd}'), "{capped}");
        assert!(capped.chars().count() < text.chars().count());
    }

    #[derive(Default)]
    struct RecordingSink {
        lines: std::sync::Arc<Mutex<Vec<String>>>,
        ids: AtomicUsize,
    }

    impl RecordingSink {
        fn shared(&self) -> std::sync::Arc<Mutex<Vec<String>>> {
            self.lines.clone()
        }

        fn record(&self, line: impl Into<String>) {
            self.lines.lock().unwrap().push(line.into());
        }

        fn lines(&self) -> Vec<String> {
            self.lines.lock().unwrap().clone()
        }

        fn count(&self, needle: &str) -> usize {
            self.lines().iter().filter(|line| line.contains(needle)).count()
        }

        fn count_opened(&self, marker: &str) -> usize {
            self.lines().iter().filter(|line| line.starts_with(&format!("open {marker} "))).count()
        }

        fn count_closed(&self, marker: &str) -> usize {
            self.lines().iter().filter(|line| line.starts_with(&format!("{marker} item-"))).count()
        }
    }

    impl ItemSink for RecordingSink {
        fn next_item_id(&self) -> String {
            format!("item-{}", self.ids.fetch_add(1, Ordering::SeqCst) + 1)
        }
        fn reply_started(&self) {
            self.record("reply-started");
        }
        fn reply_completed(&self, text: &str) {
            self.record(format!("reply-completed {text}"));
        }
        fn text_delta(&self, chunk: &str) {
            self.record(format!("delta {chunk}"));
        }
        fn reasoning_delta(&self, chunk: &str) {
            self.record(format!("reasoning {chunk}"));
        }
        fn command_completed(&self, item: CommandExecutionItem) {
            self.record(format!("command {} {}", item.item_id, item.command));
        }
        fn file_change_completed(&self, item: FileChangeItem) {
            self.record(format!("filechange {} {}", item.item_id, item.path));
        }
        fn tool_call_completed(&self, item: ToolCallItem) {
            self.record(format!("toolcall {} {}", item.item_id, item.tool));
        }
        fn command_started(&self, item: CommandExecutionItem) {
            self.record(format!("open command {} {}", item.item_id, item.command));
        }
        fn file_change_started(&self, item: FileChangeItem) {
            self.record(format!("open filechange {} {}", item.item_id, item.path));
        }
        fn tool_call_started(&self, item: ToolCallItem) {
            self.record(format!("open toolcall {} {}", item.item_id, item.tool));
        }
    }

    struct SinkWitnessTool {
        lines: std::sync::Arc<Mutex<Vec<String>>>,
        item: ItemKind,
    }

    impl Tool for SinkWitnessTool {
        fn name(&self) -> &str {
            "witness"
        }
        fn description(&self) -> &str {
            "stub that reports into the sink"
        }
        fn parameters(&self) -> Value {
            json!({"type": "object"})
        }
        fn item_kind(&self) -> ItemKind {
            self.item
        }
        fn can_run_parallel(&self, _args: &Value, _ctx: &ToolContext) -> bool {
            true
        }
        fn execute(&self, _args: &Value, _ctx: &ToolContext) -> ToolResult {
            self.lines.lock().unwrap().push("inside-execute".to_string());
            ToolResult::ok("ok")
        }
    }

    struct StubTool {
        name: &'static str,
        item: ItemKind,
        parallel: bool,
        delay: Option<std::time::Duration>,
        gate: Option<std::sync::Arc<Gate>>,
        barrier: bool,
    }

    impl StubTool {
        fn new(name: &'static str) -> StubTool {
            StubTool { name, item: ItemKind::ToolCall, parallel: false, delay: None, gate: None, barrier: false }
        }
    }

    impl Tool for StubTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "stub"
        }
        fn parameters(&self) -> Value {
            json!({"type": "object"})
        }
        fn item_kind(&self) -> ItemKind {
            self.item
        }
        fn can_run_parallel(&self, _args: &Value, _ctx: &ToolContext) -> bool {
            self.parallel
        }
        fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
            if self.barrier {
                let gate = self.gate.clone().expect("een barrier-call draagt een poort");
                gate.arrive();
                gate.wait();
            }
            if let Some(delay) = self.delay {
                std::thread::sleep(delay);
            }
            let file = args.get("file").and_then(Value::as_str).unwrap_or("-");
            ToolResult::ok(format!("({} {file})", self.name))
        }
    }

    struct WriterTool {
        writes: std::sync::Arc<AtomicUsize>,
    }

    impl Tool for WriterTool {
        fn name(&self) -> &str {
            "edit_file"
        }
        fn description(&self) -> &str {
            "stub writer"
        }
        fn parameters(&self) -> Value {
            json!({"type": "object"})
        }
        fn item_kind(&self) -> ItemKind {
            ItemKind::FileChange
        }
        fn execute(&self, args: &Value, _ctx: &ToolContext) -> ToolResult {
            let file = args.get("file").and_then(Value::as_str).unwrap_or("-").to_string();
            let mut result = ToolResult::ok(format!("written {file}"));
            let writes = self.writes.clone();
            result.undo = Some(Box::new(move || {
                writes.fetch_add(1, Ordering::SeqCst);
            }));
            result
        }
    }

    struct Gate {
        state: Mutex<GateState>,
        changed: std::sync::Condvar,
        needed: usize,
    }

    #[derive(Default)]
    struct GateState {
        inside: usize,
        max_concurrent: usize,
        released: bool,
    }

    impl Gate {
        fn new(needed: usize) -> Gate {
            Gate { state: Mutex::new(GateState::default()), changed: std::sync::Condvar::new(), needed }
        }

        fn arrive(&self) {
            let mut state = self.state.lock().unwrap();
            state.inside += 1;
            state.max_concurrent = state.max_concurrent.max(state.inside);
            if state.inside >= self.needed {
                state.released = true;
            }
            self.changed.notify_all();
        }

        fn wait(&self) {
            let mut state = self.state.lock().unwrap();
            while !state.released {
                state = self.changed.wait(state).unwrap();
            }
            state.inside -= 1;
        }

        fn peak(&self) -> usize {
            self.state.lock().unwrap().max_concurrent
        }
    }

    type ScriptedToolTurn = (String, Vec<(String, Value)>, Option<bool>);
    type SeenToolTurn = (Option<String>, Option<String>, usize);

    struct StubSource {
        script: Mutex<Vec<ScriptedToolTurn>>,
        calls: AtomicUsize,
        seen: Mutex<Vec<SeenToolTurn>>,
        estimates: Mutex<Vec<u64>>,
        last_id: Mutex<Option<String>>,
    }

    impl StubSource {
        fn prose(text: impl Into<String>) -> ScriptedToolTurn {
            (text.into(), Vec::new(), None)
        }

        fn ongoing(text: impl Into<String>) -> ScriptedToolTurn {
            (text.into(), Vec::new(), Some(false))
        }

        fn calls_for(text: impl Into<String>, calls: &[(&str, Value)]) -> ScriptedToolTurn {
            (text.into(), calls.iter().map(|(name, args)| (name.to_string(), args.clone())).collect(), None)
        }

        fn empty() -> StubSource {
            StubSource {
                script: Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                seen: Mutex::new(Vec::new()),
                estimates: Mutex::new(Vec::new()),
                last_id: Mutex::new(None),
            }
        }
    }

    impl TurnSource for StubSource {
        fn next_turn<'r>(&'r self, mut request: TurnRequest<'r>) -> TurnFuture<'r> {
            Box::pin(async move {
                let index = self.calls.fetch_add(1, Ordering::SeqCst);
                self.seen.lock().unwrap().push((
                    request.previous_response_id.map(str::to_string),
                    request.image.map(str::to_string),
                    request.history.len(),
                ));
                self.estimates.lock().unwrap().push(estimate_tokens_of(request.history));
                if let Some(delta) = request.history.last() {
                    (request.on_delta)(&delta.content);
                }
                (request.on_reasoning)("denk");
                let (text, wanted, end_turn) = {
                    let script = self.script.lock().unwrap();
                    script.get(index).cloned().unwrap_or_else(|| Self::prose("einde"))
                };
                let id = format!("resp-{index}");
                *self.last_id.lock().unwrap() = Some(id.clone());
                let turns = wanted
                    .into_iter()
                    .enumerate()
                    .map(|(n, (name, args))| FunctionCall {
                        call_id: Some(format!("call-{index}-{n}")),
                        name,
                        arguments: args.to_string(),
                    })
                    .collect();
                Turn { text, response_id: Some(id), function_calls: turns, end_turn, ..Turn::text(String::new()) }
            })
        }
    }

    fn one(tool: StubTool) -> ToolRegistry {
        ToolRegistry::new(vec![Box::new(tool)])
    }

    fn two_readers() -> ToolRegistry {
        let mut reader_a = StubTool::new("read_file");
        reader_a.parallel = true;
        let mut reader_b = StubTool::new("grep");
        reader_b.parallel = true;
        ToolRegistry::new(vec![Box::new(reader_a), Box::new(reader_b)])
    }

    fn writer_only() -> ToolRegistry {
        ToolRegistry::new(vec![Box::new(WriterTool { writes: std::sync::Arc::new(AtomicUsize::new(0)) })])
    }

    async fn drive(
        registry: &ToolRegistry,
        source: &StubSource,
        history: &[Msg],
        ctx: &ToolContext,
        max_iterations: u32,
        configure: impl FnOnce(ToolLoop<'_>) -> ToolLoop<'_>,
    ) -> (LoopOutcome, RecordingSink) {
        let sink = RecordingSink::default();
        let outcome = drive_into(registry, source, history, ctx, max_iterations, configure, &sink).await;
        (outcome, sink)
    }

    async fn drive_into(
        registry: &ToolRegistry,
        source: &StubSource,
        history: &[Msg],
        ctx: &ToolContext,
        max_iterations: u32,
        configure: impl FnOnce(ToolLoop<'_>) -> ToolLoop<'_>,
        sink: &RecordingSink,
    ) -> LoopOutcome {
        let mut run = LoopRun {
            history,
            ctx,
            previous_response_id: None,
            image: None,
            on_delta: Box::new(|_| {}),
            on_reasoning: Box::new(|_| {}),
            on_message: Box::new(|_| {}),
            sink,
        };
        let loop_ = configure(ToolLoop::new(source, registry, max_iterations));
        loop_.run(&mut run).await
    }

    async fn drive_chained(
        registry: &ToolRegistry,
        source: &StubSource,
        history: &[Msg],
        ctx: &ToolContext,
        max_iterations: u32,
        configure: impl FnOnce(ToolLoop<'_>) -> ToolLoop<'_>,
        (sink, previous): (&RecordingSink, Option<&str>),
    ) -> LoopOutcome {
        let mut run = LoopRun {
            history,
            ctx,
            previous_response_id: previous,
            image: None,
            on_delta: Box::new(|_| {}),
            on_reasoning: Box::new(|_| {}),
            on_message: Box::new(|_| {}),
            sink,
        };
        let loop_ = configure(ToolLoop::new(source, registry, max_iterations).chain_response_id(true));
        loop_.run(&mut run).await
    }

    fn source(script: Vec<ScriptedToolTurn>) -> StubSource {
        StubSource {
            script: Mutex::new(script),
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            estimates: Mutex::new(Vec::new()),
            last_id: Mutex::new(None),
        }
    }

    fn turns(source: &StubSource) -> usize {
        source.calls.load(Ordering::SeqCst)
    }

    fn seen(source: &StubSource) -> Vec<(Option<String>, Option<String>, usize)> {
        source.seen.lock().unwrap().clone()
    }

    fn ctx() -> ToolContext {
        ToolContext::for_folder("/", true, true, true)
    }

    #[tokio::test]
    async fn a_card_is_open_while_the_tool_runs_and_closes_the_same_row() {
        let reader = StubTool::new("read_file");
        let reg = ToolRegistry::new(vec![Box::new(reader)]);
        let src = source(vec![
            StubSource::calls_for("kijk", &[("read_file", json!({"file": "a"}))]),
            StubSource::prose("klaar"),
        ]);
        let sink = RecordingSink::default();
        let outcome = drive_into(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l, &sink).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        let lines = sink.lines();
        let opened = lines.iter().position(|l| l.starts_with("open toolcall")).expect("rij geopend");
        let closed = lines.iter().position(|l| l.starts_with("toolcall item")).expect("rij gesloten");
        assert!(opened < closed, "kaart open vóór de afronding: {lines:?}");
        assert_eq!(id_of(&lines[opened]), id_of(&lines[closed]), "één rij per call: {lines:?}");
    }

    #[tokio::test]
    async fn a_decision_asked_inside_execute_finds_its_card_already_open() {
        let sink = RecordingSink::default();
        let witness = SinkWitnessTool { lines: sink.shared(), item: ItemKind::FileChange };
        let reg = ToolRegistry::new(vec![Box::new(witness)]);
        let src = source(vec![
            StubSource::calls_for("schrijf", &[("witness", json!({"file": "b"}))]),
            StubSource::prose("klaar"),
        ]);
        let outcome = drive_into(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l, &sink).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        let lines = sink.lines();
        let opened = lines.iter().position(|l| l.starts_with("open filechange")).expect("schrijfkaart geopend");
        let inside = lines.iter().position(|l| l == "inside-execute").expect("de tool heeft gewerkt");
        let closed = lines.iter().position(|l| l.starts_with("filechange item")).expect("gesloten");
        assert!(opened < inside, "gemeld aan een rij die er al stond: {lines:?}");
        assert!(inside < closed, "dezelfde rij sluit ná het werk: {lines:?}");
        assert!(lines[opened].contains('b'), "de kaart noemt het pad dat de call vroeg: {lines:?}");
        assert_eq!(id_of(&lines[opened]), id_of(&lines[closed]), "openen en sluiten gaan over één rij");
    }

    #[tokio::test]
    async fn a_fanned_out_batch_opens_one_card_per_call() {
        let mut a = StubTool::new("read_file");
        a.parallel = true;
        a.delay = Some(std::time::Duration::from_millis(40));
        let mut b = StubTool::new("grep");
        b.parallel = true;
        let reg = ToolRegistry::new(vec![Box::new(a), Box::new(b)]);
        let src = source(vec![
            StubSource::calls_for(
                "twee lezingen",
                &[("read_file", json!({"file": "a"})), ("grep", json!({"file": "b"}))],
            ),
            StubSource::prose("klaar"),
        ]);
        let sink = RecordingSink::default();
        let outcome = drive_into(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l, &sink).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        let lines = sink.lines();
        let opened: Vec<usize> =
            lines.iter().enumerate().filter(|(_, l)| l.starts_with("open ")).map(|(i, _)| i).collect();
        assert_eq!(opened.len(), 2, "elke call opent een rij: {lines:?}");
        assert!(
            lines[opened[0]].contains("read_file") && lines[opened[1]].contains("grep"),
            "de openingen volgen het model: {lines:?}"
        );
        for marker in ["command", "filechange", "toolcall"] {
            let opens: Vec<Option<String>> =
                lines.iter().filter(|l| l.starts_with(&format!("open {marker} "))).map(|l| id_of(l)).collect();
            let closed: Vec<Option<String>> =
                lines.iter().filter(|l| l.starts_with(&format!("{marker} item"))).map(|l| id_of(l)).collect();
            assert_eq!(
                opens, closed,
                "elke opening sluit op dezelfde rij, in dezelfde volgorde: {marker} in {lines:?}"
            );
        }
    }

    fn id_of(line: &str) -> Option<String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        words.get(words.len().saturating_sub(2)).copied().map(str::to_string)
    }

    #[tokio::test]
    async fn a_prose_turn_ends_the_run_without_calling_a_tool() {
        let reg = two_readers();
        let src = source(vec![StubSource::prose("het antwoord")]);
        let (outcome, sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        let LoopOutcome::Completed { final_text, cap_reached, steps, .. } = &outcome else {
            panic!("verwacht een finale, got {outcome:?}");
        };
        assert_eq!(final_text, "het antwoord");
        assert!(!*cap_reached, "een beurt zonder calls is geen kap");
        assert_eq!(steps.len(), 1);
        assert!(steps[0].calls.is_empty());
        assert_eq!(turns(&src), 1);
        assert_eq!(sink.count("reply-started"), 1);
        assert_eq!(sink.count("reply-completed het antwoord"), 1);
    }

    #[tokio::test]
    async fn one_tool_call_returns_and_the_next_turn_finishes() {
        let reg = two_readers();
        let src = source(vec![
            StubSource::calls_for(" ik lees even", &[("read_file", json!({"file": "a.txt"}))]),
            StubSource::prose("klaar"),
        ]);
        let (outcome, sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        let LoopOutcome::Completed { steps, messages, cap_reached, .. } = &outcome else {
            panic!("verwacht een finale, got {outcome:?}");
        };
        assert!(!*cap_reached);
        assert_eq!(steps.len(), 2, "één call-stap en één finale");
        assert_eq!(steps[0].calls.len(), 1);
        assert_eq!(steps[0].results[0].output, "(read_file a.txt)");
        let obs = messages.iter().find(|m| m.role == "user").expect("observatie ontbreekt");
        assert!(obs.content.contains(" succeeded (ok=true): (read_file a.txt)"), "{}", obs.content);
        assert!(obs.content.contains("call-0-0"), "de call-id van de bron staat erin");
        assert_eq!(
            sink.lines(),
            vec![
                "reply-started",
                "delta vraag",
                "reasoning denk",
                "reply-completed  ik lees even",
                "open toolcall item-1 read_file",
                "toolcall item-1 read_file",
                "reply-started",
                "delta Tool observation for call call-0-0: `read_file` succeeded (ok=true): (read_file a.txt)",
                "reasoning denk",
                "reply-completed klaar",
            ]
        );
    }

    #[tokio::test]
    async fn given_a_news_fetch_announcement_when_the_model_continues_then_the_edit_requires_approval() {
        // Given a model that announces the action before eventually sending a tool call.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("news.txt");
        std::fs::write(&file, "old").unwrap();
        let registry = ToolRegistry::new(vec![Box::new(crate::edit_file::EditFileTool)]);
        let source = source(vec![
            StubSource::ongoing("Ik haal het nieuws opnieuw op."),
            StubSource::calls_for(
                format!("Proceeding.\n{FINAL_DONE}"),
                &[(
                    "edit_file",
                    json!({
                        "file": "news.txt", "edits": [{"old_text": "old", "new_text": "updated"}]
                    }),
                )],
            ),
            StubSource::prose(format!("De wijziging is geweigerd.\n{FINAL_BLOCKED}")),
        ]);
        let approvals = std::sync::Arc::new(AtomicUsize::new(0));
        let observed = approvals.clone();
        let mut context = ToolContext::for_folder(dir.path(), true, true, false);
        context.approve = Box::new(move |path, _| {
            assert_eq!(path, "news.txt");
            observed.fetch_add(1, Ordering::SeqCst);
            false
        });

        // When the user requests the news.
        let (outcome, _) = drive(&registry, &source, &[Msg::user("Haal het nieuws op")], &context, 4, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        // Then the turn continues once and the declined edit never reaches disk.
        assert_eq!(turns(&source), 3);
        assert_eq!(approvals.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "old");
        assert!(!outcome.messages().iter().any(is_retry_nudge));
        assert!(
            matches!(outcome, LoopOutcome::Completed { final_text, .. } if final_text == "De wijziging is geweigerd.")
        );
    }

    #[test]
    fn given_a_final_marker_split_across_chunks_when_streamed_then_only_answer_text_is_visible() {
        let mut pending = String::new();
        let visible: String = ["Reported.\n[", "[BAUDET_", "DONE", "]]"]
            .iter()
            .map(|chunk| filter_completion_delta(chunk, &mut pending))
            .collect();

        assert_eq!(visible, "Reported.\n");
        assert!(pending.is_empty());
    }

    #[tokio::test]
    async fn given_a_model_streams_a_completion_marker_when_the_tool_turn_finishes_then_the_marker_stays_internal() {
        struct MarkerSource;
        impl TurnSource for MarkerSource {
            fn next_turn<'r>(&'r self, mut request: TurnRequest<'r>) -> TurnFuture<'r> {
                Box::pin(async move {
                    for part in ["Ready.\n[", "[BAUDET_", "DONE]]"] {
                        (request.on_delta)(part);
                    }
                    Turn::text("Ready.\n[[BAUDET_DONE]]")
                })
            }
        }

        let registry = two_readers();
        for require_completion in [true, false] {
            let sink = RecordingSink::default();
            let outcome = ToolLoop::new(&MarkerSource, &registry, 4)
                .require_completion(require_completion)
                .run(&mut LoopRun {
                    history: &[Msg::user("Check the result.")],
                    ctx: &ctx(),
                    previous_response_id: None,
                    image: None,
                    on_delta: Box::new(|_| {}),
                    on_reasoning: Box::new(|_| {}),
                    on_message: Box::new(|_| {}),
                    sink: &sink,
                })
                .await;
            let LoopOutcome::Completed { final_text, final_turn, messages, .. } = outcome else {
                panic!("the answer should complete");
            };
            assert_eq!(final_text, "Ready.");
            assert_eq!(final_turn.incomplete_reason, None);
            assert_eq!(messages.last().unwrap().content, "Ready.");
            assert!(sink.lines().iter().all(|line| !line.contains("BAUDET") && !line.contains('[')));
        }
    }

    #[tokio::test]
    async fn given_tools_when_the_model_returns_news_then_the_answer_completes_without_retry() {
        let registry = two_readers();
        let answer = "Ik heb het nieuws opgehaald. Het belangrijkste bericht staat bovenaan.";
        let source = source(vec![StubSource::prose(format!("{answer}\n{FINAL_DONE}"))]);

        let (outcome, _) = drive(&registry, &source, &[Msg::user("Haal het nieuws op")], &ctx(), 4, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        assert_eq!(turns(&source), 1);
        assert!(matches!(outcome, LoopOutcome::Completed { final_text, .. } if final_text == answer));
    }

    #[tokio::test]
    async fn given_a_steer_during_a_tool_turn_when_the_next_model_request_starts_then_it_receives_the_steer() {
        let registry = two_readers();
        let source = source(vec![
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
            StubSource::prose(format!("Alleen de samenvatting.\n{FINAL_DONE}")),
        ]);
        let queue = Mutex::new(VecDeque::from(["Geef alleen een samenvatting.".to_owned()]));

        let sink = RecordingSink::default();
        let outcome = ToolLoop::new(&source, &registry, 3)
            .require_completion(true)
            .with_steering(Some(&queue))
            .run(&mut LoopRun {
                history: &[Msg::user("Lees het bestand")],
                ctx: &ctx(),
                previous_response_id: None,
                image: None,
                on_delta: Box::new(|_| {}),
                on_reasoning: Box::new(|_| {}),
                on_message: Box::new(|_| {}),
                sink: &sink,
            })
            .await;

        assert_eq!(turns(&source), 2);
        assert!(queue.lock().unwrap().is_empty());
        assert_eq!(sink.count("delta Lees het bestand"), 1);
        assert_eq!(sink.count("delta Geef alleen een samenvatting."), 1);
        assert_eq!(
            outcome
                .messages()
                .iter()
                .filter(|msg| msg.role == "user" && msg.content == "Geef alleen een samenvatting.")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn given_oversized_steering_when_another_request_fits_then_the_steering_stays_queued() {
        let registry = two_readers();
        let source = source(vec![
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
            StubSource::prose("Summary."),
        ]);
        let steering = "x".repeat(3_000);
        let queue = Mutex::new(VecDeque::from([steering.clone()]));
        let sink = RecordingSink::default();

        let outcome = ToolLoop::new(&source, &registry, 1)
            .context_ceiling(100)
            .with_steering(Some(&queue))
            .run(&mut LoopRun {
                history: &[Msg::user("Read one file")],
                ctx: &ctx(),
                previous_response_id: None,
                image: None,
                on_delta: Box::new(|_| {}),
                on_reasoning: Box::new(|_| {}),
                on_message: Box::new(|_| {}),
                sink: &sink,
            })
            .await;

        assert!(
            matches!(outcome, LoopOutcome::Completed { ref final_text, cap_reached: true, .. } if final_text == "Summary.")
        );
        assert_eq!(turns(&source), 2);
        assert_eq!(queue.lock().unwrap().front(), Some(&steering));
        assert!(!outcome.messages().iter().any(|msg| msg.content == steering));
    }

    #[tokio::test]
    async fn given_a_complete_answer_when_no_marker_is_present_then_it_finishes_immediately() {
        let registry = two_readers();
        let answer = "Ik ga het bestand nu aanpassen.";
        let source = source(vec![StubSource::prose(answer)]);

        let (outcome, sink) = drive(&registry, &source, &[Msg::user("Geef het overzicht")], &ctx(), 4, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        assert_eq!(turns(&source), 1);
        assert_eq!(
            sink.lines(),
            vec![
                "reply-started",
                "delta Geef het overzicht",
                "reasoning denk",
                "reply-completed Ik ga het bestand nu aanpassen.",
            ]
        );
        let LoopOutcome::Completed { final_text, final_turn, messages, .. } = outcome else {
            panic!("the plain answer should complete the turn");
        };
        assert_eq!(final_text, answer);
        assert_eq!(final_turn.incomplete_reason, None);
        assert_eq!(messages.iter().map(|msg| msg.content.as_str()).collect::<Vec<_>>(), [answer]);
    }

    #[tokio::test]
    async fn given_two_identical_calls_when_a_third_is_requested_then_execution_stops_before_it_runs() {
        let registry = two_readers();
        let source = source(vec![
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
        ]);

        let (outcome, _) = drive(&registry, &source, &[Msg::user("Lees de bron")], &ctx(), 8, |loop_| loop_).await;

        let LoopOutcome::CapReached { steps, incomplete_reason, .. } = outcome else {
            panic!("the repeated call should stop the turn");
        };
        assert_eq!(turns(&source), 3);
        assert_eq!(steps.iter().map(|step| step.results.len()).sum::<usize>(), 2);
        assert!(incomplete_reason.contains("read_file"));
    }

    #[tokio::test]
    async fn given_two_identical_calls_when_the_arguments_change_then_the_third_call_runs() {
        let registry = two_readers();
        let source = source(vec![
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
            StubSource::calls_for("", &[("read_file", json!({"file": "second.txt"}))]),
            StubSource::prose("Beide bronnen gelezen."),
        ]);

        let (outcome, _) = drive(&registry, &source, &[Msg::user("Lees de bronnen")], &ctx(), 8, |loop_| loop_).await;

        let LoopOutcome::Completed { steps, .. } = outcome else {
            panic!("the call with different arguments should run");
        };
        assert_eq!(
            steps.iter().flat_map(|step| &step.results).last().map(|result| result.output.as_str()),
            Some("(read_file second.txt)")
        );
    }

    #[tokio::test]
    async fn given_a_tool_call_after_a_retry_when_the_model_stalls_again_then_one_more_retry_can_use_a_tool() {
        let registry = two_readers();
        let source = source(vec![
            StubSource::ongoing("Ik lees de eerste bron."),
            StubSource::calls_for("", &[("read_file", json!({"file": "first.txt"}))]),
            StubSource::ongoing("Ik lees ook de tweede bron."),
            StubSource::calls_for("", &[("read_file", json!({"file": "second.txt"}))]),
            StubSource::prose(format!("Beide bronnen gelezen.\n{FINAL_DONE}")),
        ]);

        let (outcome, _) = drive(&registry, &source, &[Msg::user("Vergelijk beide bronnen")], &ctx(), 2, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        let LoopOutcome::Completed { final_text, final_turn, steps, .. } = outcome else {
            panic!("both calls fit within the two tool rounds");
        };
        assert_eq!(turns(&source), 5);
        assert_eq!(final_turn.incomplete_reason, None);
        assert_eq!(final_text, "Beide bronnen gelezen.");
        assert_eq!(
            steps.iter().flat_map(|step| &step.results).map(|result| result.output.as_str()).collect::<Vec<_>>(),
            ["(read_file first.txt)", "(read_file second.txt)"]
        );
    }

    #[tokio::test]
    async fn given_an_announced_commit_when_the_retry_calls_git_then_the_commit_call_runs() {
        let registry = ToolRegistry::new(vec![Box::new(StubTool::new("git"))]);
        let announcement = "Ik commit de gestagede bestanden.";
        let arguments = json!({"command": "commit", "message": "Document workspace approval"});
        let source = source(vec![
            StubSource::ongoing(announcement),
            StubSource::calls_for("", &[("git", arguments.clone())]),
            StubSource::prose(format!("De commit is gemaakt.\n{FINAL_DONE}")),
        ]);

        let (outcome, _) =
            drive(&registry, &source, &[Msg::user("Commit de gestagede bestanden")], &ctx(), 4, |loop_| {
                loop_.require_completion(true)
            })
            .await;

        let LoopOutcome::Completed { final_turn, steps, .. } = outcome else {
            panic!("the commit should complete");
        };
        assert_eq!(final_turn.incomplete_reason, None);
        assert_eq!(steps[0].calls[0].arguments, arguments);
        assert_eq!(steps[0].results[0].output, "(git -)");
    }

    #[tokio::test]
    async fn given_an_announced_edit_when_recovery_returns_a_final_answer_then_that_answer_is_shown() {
        let registry = two_readers();
        let answer = "Dit project heeft geen schrijfrechten.";
        let source = source(vec![StubSource::ongoing("Ik ga het bestand nu aanpassen."), StubSource::prose(answer)]);

        let (outcome, sink) = drive(&registry, &source, &[Msg::user("Pas het bestand aan")], &ctx(), 4, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        assert_eq!(turns(&source), 2);
        assert!(sink.lines().contains(&format!("reply-completed {answer}")));
        assert!(matches!(outcome, LoopOutcome::Completed { final_text, final_turn, .. }
            if final_text == answer && final_turn.incomplete_reason.is_none()));
    }

    #[tokio::test]
    async fn given_a_malformed_call_when_the_model_recovers_then_the_tool_runs_and_the_answer_is_kept() {
        let registry = two_readers();
        let source = source(vec![
            StubSource::prose("```baudet-tool\n{invalid JSON\n```"),
            StubSource::calls_for("", &[("read_file", json!({"file": "notes.txt"}))]),
            StubSource::prose("De notities zijn gelezen."),
        ]);

        let (outcome, _) = drive(&registry, &source, &[Msg::user("Lees de notities")], &ctx(), 4, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        let LoopOutcome::Completed { final_text, steps, final_turn, .. } = outcome else {
            panic!("recovery should finish the task");
        };
        assert_eq!(turns(&source), 3);
        assert_eq!(steps[0].results[0].output, "(read_file notes.txt)");
        assert_eq!(final_text, "De notities zijn gelezen.");
        assert!(final_turn.incomplete_reason.is_none());
    }

    #[tokio::test]
    async fn given_a_declined_edit_when_the_model_calls_again_then_no_second_approval_is_requested() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "old").unwrap();
        let registry = ToolRegistry::new(vec![Box::new(crate::edit_file::EditFileTool)]);
        let arguments = json!({"file": "notes.txt", "edits": [{"old_text": "old", "new_text": "updated"}]});
        let source = source(vec![
            StubSource::calls_for("", &[("edit_file", arguments.clone()), ("edit_file", arguments.clone())]),
            StubSource::calls_for("", &[("edit_file", arguments)]),
        ]);
        let approvals = std::sync::Arc::new(AtomicUsize::new(0));
        let observed = approvals.clone();
        let mut context = ToolContext::for_folder(dir.path(), true, true, false);
        context.approve = Box::new(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            false
        });

        let (outcome, _) = drive(&registry, &source, &[Msg::user("Update notes")], &context, 4, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        assert_eq!(approvals.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "old");
        assert!(matches!(outcome, LoopOutcome::CapReached { incomplete_reason, .. }
            if incomplete_reason == APPROVAL_DENIED_REASON));
    }

    #[tokio::test]
    async fn given_an_announcement_retry_when_the_model_only_promises_again_then_the_turn_reports_missing_completion() {
        let registry = two_readers();
        let source = source(vec![
            StubSource::ongoing("Ik haal het nieuws opnieuw op."),
            StubSource::ongoing("Ik zal de bron openen."),
            StubSource::ongoing("Ik haal 'm opnieuw op — nu de volledige feed, zodat ik de nieuwste items (die vooraan staan) goed kan zien."),
        ]);

        let (outcome, _) = drive(&registry, &source, &[Msg::user("Haal het nieuws op")], &ctx(), 4, |loop_| {
            loop_.require_completion(true)
        })
        .await;

        assert_eq!(turns(&source), 3);
        assert!(matches!(outcome, LoopOutcome::Completed { final_turn, .. }
            if final_turn.incomplete_reason.as_deref() == Some(MISSING_COMPLETION)));
    }

    #[tokio::test]
    async fn the_nudge_fights_a_blank_turn_but_never_reaches_the_transcript() {
        let reg = two_readers();
        let src = source(vec![StubSource::prose("..."), StubSource::prose("."), StubSource::prose("nu wel")]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 6, |l| l).await;
        let LoopOutcome::Completed { final_text, messages, .. } = &outcome else {
            panic!("verwacht een finale, got {outcome:?}");
        };
        assert_eq!(final_text, "nu wel");
        assert_eq!(turns(&src), 3, "twee nudges en dan de echte beurt");
        let counts: Vec<usize> = seen(&src).iter().map(|(_, _, len)| *len).collect();
        assert_eq!(counts, vec![1, 2, 3], "de werkende kop groeit met alleen de nudge erbij");
        assert!(!messages.iter().any(|m| m.content == BLANK_NUDGE), "de nudge blijft buiten het transcript");
        assert_eq!(messages.len(), 1, "alleen de echte finale wordt gepersisteerd");
    }

    #[tokio::test]
    async fn a_source_that_stays_blank_ends_at_the_blank_ceiling() {
        let reg = two_readers();
        let blanks = StubSource::prose(" ");
        let src = source(vec![blanks.clone(), blanks.clone(), blanks.clone(), blanks]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 9, |l| l).await;
        assert_eq!(turns(&src), 3);
        let LoopOutcome::Completed { final_text, .. } = &outcome else { panic!("got {outcome:?}") };
        assert_eq!(final_text, " ");
    }

    #[tokio::test]
    async fn an_empty_tool_turn_settles_in_prose_before_the_cap() {
        let reg = two_readers();
        let asking = StubSource::calls_for("werk", &[("read_file", json!({"file": "a"}))]);
        let src = source(vec![asking.clone(), asking, StubSource::prose("genoeg gedaan")]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 2, |l| l).await;
        let LoopOutcome::Completed { cap_reached, steps, messages, final_text, .. } = &outcome else {
            panic!("verwacht een finale, got {outcome:?}");
        };
        assert!(*cap_reached, "het antwoord kwam pas na het budget");
        assert_eq!(steps.len(), 3, "twee call-stappen en de settle-beurt");
        assert_eq!(turns(&src), 3, "twee beurten plus de settle-poging");
        assert!(steps[2].calls.is_empty(), "de settle-stap vraagt niets");
        assert_eq!(final_text, "genoeg gedaan");
        assert_eq!(messages.last().map(|m| m.content.as_str()), Some("genoeg gedaan"));
    }

    #[tokio::test]
    async fn given_distinct_tool_calls_when_the_iteration_budget_is_spent_then_the_loop_reports_the_cap() {
        let reg = two_readers();
        let src = source(
            ["a", "b", "c", "d"]
                .into_iter()
                .map(|file| StubSource::calls_for("werk", &[("read_file", json!({"file": file}))]))
                .collect(),
        );
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 3, |l| l).await;
        let LoopOutcome::CapReached { incomplete_reason, steps, .. } = &outcome else {
            panic!("verwacht een kap, got {outcome:?}")
        };
        assert_eq!(incomplete_reason, MAX_ITERATIONS_REASON);
        assert_eq!(steps.len(), 3, "alleen de call-stappen; de settle-beurt vroeg weer een call");
        assert_eq!(turns(&src), 4, "drie beurten plus de settle-poging");
    }

    #[tokio::test]
    async fn an_empty_registry_offers_the_model_no_tools() {
        let reg = ToolRegistry::default();
        assert!(reg.is_empty());
        let src = source(vec![StubSource::prose("antwoord")]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 3, |l| l).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        assert_eq!(turns(&src), 1);
    }

    #[tokio::test]
    async fn the_card_kind_comes_from_the_tool_and_undos_are_carried() {
        let reg = writer_only();
        let src = source(vec![
            StubSource::calls_for("schrijf", &[("edit_file", json!({"file": "g.txt"}))]),
            StubSource::prose("gedaan"),
        ]);
        let (outcome, sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        let lines = sink.lines();
        assert!(lines.iter().any(|l| l == "filechange item-1 g.txt"), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("toolcall")), "niet de generieke kaart: {lines:?}");
        let LoopOutcome::Completed { undos, .. } = &outcome else { panic!("got {outcome:?}") };
        assert_eq!(undos.len(), 1);
        (undos[0])();
    }

    #[tokio::test]
    async fn an_unknown_tool_is_reported_as_a_failed_observation() {
        let reg = two_readers();
        let src = source(vec![
            StubSource::calls_for("vreemd", &[("bestaan_niet", json!({}))]),
            StubSource::prose("ik stel bij"),
        ]);
        let (outcome, sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        assert!(sink.lines().iter().any(|l| l.starts_with("toolcall item-1 bestaan_niet")), "{:?}", sink.lines());
        let obs = outcome.messages().iter().find(|m| m.role == "user").expect("observatie");
        assert!(obs.content.contains("failed (ok=false): no tool named"), "{}", obs.content);
    }

    #[tokio::test]
    async fn streaming_reaches_both_the_sink_and_the_caller() {
        let reg = two_readers();
        let src = source(vec![StubSource::prose("antwoord")]);
        let rights = ctx();
        let sink = RecordingSink::default();
        let deltas = std::sync::Arc::new(Mutex::new(Vec::new()));
        let reasonings = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen_deltas = deltas.clone();
        let seen_reasonings = reasonings.clone();
        let mut run = LoopRun {
            history: &[Msg::user("losse tekst")],
            ctx: &rights,
            previous_response_id: None,
            image: None,
            on_delta: Box::new(move |chunk| deltas.lock().unwrap().push(chunk.to_string())),
            on_reasoning: Box::new(move |chunk| reasonings.lock().unwrap().push(chunk.to_string())),
            on_message: Box::new(|_| {}),
            sink: &sink,
        };
        let outcome = ToolLoop::new(&src, &reg, 3).run(&mut run).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        assert_eq!(*seen_deltas.lock().unwrap(), vec!["losse tekst".to_string()]);
        assert_eq!(*seen_reasonings.lock().unwrap(), vec!["denk".to_string()]);
        assert_eq!(sink.count("delta losse tekst"), 1);
        assert_eq!(sink.count("reasoning denk"), 1);
    }

    #[tokio::test]
    async fn an_image_plays_once_and_a_chain_rides_only_when_asked() {
        let reg = two_readers();
        let asking = StubSource::calls_for("werk", &[("read_file", json!({"file": "a"}))]);
        let src = source(vec![asking, StubSource::prose("klaar")]);
        let rights = ctx();
        let sink = RecordingSink::default();
        let mut run = LoopRun {
            history: &[Msg::user("bekijk dit")],
            ctx: &rights,
            previous_response_id: Some("resp-uit-de-sessie"),
            image: Some("base64-afbeelding"),
            on_delta: Box::new(|_| {}),
            on_reasoning: Box::new(|_| {}),
            on_message: Box::new(|_| {}),
            sink: &sink,
        };
        let outcome = ToolLoop::new(&src, &reg, 4).chain_response_id(true).run(&mut run).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        let looked = seen(&src);
        assert_eq!(looked[0].1.as_deref(), Some("base64-afbeelding"));
        assert_eq!(looked[1].1, None, "een beeld speelt niet twee keer mee");
        assert_eq!(looked[0].0.as_deref(), Some("resp-uit-de-sessie"));
        assert_eq!(looked[1].0.as_deref(), Some("resp-0"));
        assert_eq!(outcome.response_id(), Some("resp-1"));
    }

    #[tokio::test]
    async fn without_a_chain_every_turn_starts_from_the_client() {
        let reg = two_readers();
        let asking = StubSource::calls_for("werk", &[("read_file", json!({"file": "a"}))]);
        let src = source(vec![asking, StubSource::prose("klaar")]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        let looked = seen(&src);
        assert_eq!(looked[0].0, None);
        assert_eq!(looked[1].0, None);
        assert_eq!(outcome.response_id(), Some("resp-1"));
    }

    #[tokio::test]
    async fn a_chained_run_stops_before_a_request_it_cannot_afford() {
        let reg = two_readers();
        let src =
            source(vec![StubSource::calls_for("had nooit mogen starten", &[("read_file", json!({"file": "a"}))])]);
        let sink = RecordingSink::default();
        let history = [Msg::user("x".repeat(3_000))];
        assert!(estimate_tokens_of(&history) > 10, "de kop moet het plafond overschrijden");
        let outcome = drive_chained(
            &reg,
            &src,
            &history,
            &ctx(),
            4,
            |l| l.context_ceiling(10),
            (&sink, Some("resp-vorige-beurt")),
        )
        .await;
        let LoopOutcome::CapReached { incomplete_reason, steps, .. } = &outcome else {
            panic!("verwacht een kap, got {outcome:?}");
        };
        assert_eq!(incomplete_reason, CONTEXT_LIMIT_REASON);
        assert!(steps.is_empty(), "geen enkele stap: het verzoek is nooit verstuurd");
        assert_eq!(turns(&src), 0, "de bron heeft geen enkele beurt gezien");
        assert!(sink.lines().is_empty(), "er is niets op het scherm gezet: {:?}", sink.lines());
    }

    #[tokio::test]
    async fn a_chained_run_keeps_going_while_the_ceiling_leaves_room() {
        let reg = two_readers();
        let asking = StubSource::calls_for("werk", &[("read_file", json!({"file": "a"}))]);
        let src = source(vec![asking.clone(), asking, StubSource::prose("had af kunnen sluiten")]);
        let history = [Msg::user("vraag")];
        assert!(estimate_tokens_of(&history) <= 60, "de eerste beurt moet door het plafond heen passen");
        let outcome = drive_chained(
            &reg,
            &src,
            &history,
            &ctx(),
            5,
            |l| l.context_ceiling(60),
            (&RecordingSink::default(), Some("resp-vorige-beurt")),
        )
        .await;
        let LoopOutcome::CapReached { incomplete_reason, steps, .. } = &outcome else {
            panic!("verwacht een kap, got {outcome:?}");
        };
        assert_eq!(incomplete_reason, CONTEXT_LIMIT_REASON);
        assert_eq!(steps.len(), 2, "twee betaalbare beurten draaiden, het derde verzoek niet");
        assert_eq!(turns(&src), 2, "het derde verzoek is nooit verstuurd");
        let verzocht = src.estimates.lock().unwrap().clone();
        assert_eq!(verzocht.len(), 2, "de bron zag precies twee verzoeken");
        assert!(verzocht.iter().all(|e| *e <= 60), "élk verzoek dat de bron zag, pastte: {verzocht:?}");
        println!("schatting per verzoek dat de bron zag: {verzocht:?} van plafond 60");
    }

    #[tokio::test]
    async fn the_ceiling_is_enforced_without_a_server_session() {
        let reg = two_readers();
        let asking = StubSource::calls_for("werk", &[("read_file", json!({"file": "a"}))]);
        let src = source(vec![asking, StubSource::prose("klaar")]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 5, |l| l.context_ceiling(1)).await;
        assert!(matches!(outcome, LoopOutcome::CapReached { incomplete_reason, .. }
            if incomplete_reason == CONTEXT_LIMIT_REASON));
        assert_eq!(turns(&src), 0);
    }

    #[tokio::test]
    async fn given_an_exhausted_iteration_budget_when_context_also_overflows_then_the_context_stop_takes_precedence() {
        let output = "saved observation ".repeat(200);
        let reg = ToolRegistry::new(vec![Box::new(StubToolWithOutput {
            inner: StubTool::new("read_file"),
            output: output.clone(),
        })]);
        let src = source(vec![
            StubSource::calls_for("Inspect the file", &[("read_file", json!({"file": "a"}))]),
            StubSource::prose("This request should not be sent"),
        ]);
        let history = [Msg::user("Review the project")];
        let (outcome, _) = drive(&reg, &src, &history, &ctx(), 1, |loop_| loop_.context_ceiling(100)).await;
        let LoopOutcome::CapReached { incomplete_reason, messages, steps, .. } = outcome else {
            panic!("expected the context ceiling to stop the final request");
        };
        assert_eq!(incomplete_reason, CONTEXT_LIMIT_REASON);
        assert_eq!(turns(&src), 1);
        assert_eq!(steps[0].results[0].output, output);
        assert!(messages.iter().any(|msg| msg.content.contains(&output)));
    }

    #[tokio::test]
    async fn a_budget_of_zero_still_leaves_the_loop_one_request() {
        let reg = one(StubTool::new("read_file"));
        let src = source(vec![StubSource::prose("een enkele beurt volstond")]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 0, |l| l).await;
        assert!(matches!(outcome, LoopOutcome::Completed { .. }), "budget 0 mag de lus niet leeg maken: {outcome:?}");
        assert_eq!(turns(&src), 1, "één verzoek, niet nul");
    }

    #[tokio::test]
    async fn a_batch_that_must_run_serially_stays_serial() {
        let mut reader = StubTool::new("read_file");
        reader.parallel = true;
        reader.delay = Some(std::time::Duration::from_millis(60));
        let reg = ToolRegistry::new(vec![
            Box::new(reader),
            Box::new(WriterTool { writes: std::sync::Arc::new(AtomicUsize::new(0)) }),
        ]);
        let src = source(vec![
            StubSource::calls_for(
                "lees en schrijf",
                &[("read_file", json!({"file": "a"})), ("edit_file", json!({"file": "b"}))],
            ),
            StubSource::prose("klaar"),
        ]);
        let started = std::time::Instant::now();
        let (outcome, sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        let elapsed = started.elapsed();
        assert!(matches!(outcome, LoopOutcome::Completed { .. }));
        assert!(elapsed >= std::time::Duration::from_millis(55), "serialiteit moet meetbaar zijn: {elapsed:?}");
        let lines = sink.lines();
        let read = lines.iter().position(|l| l.starts_with("toolcall")).unwrap();
        let write = lines.iter().position(|l| l.starts_with("filechange")).unwrap();
        assert!(read < write, "de kaarten volgen het model, niet de afloop: {lines:?}");
    }

    #[tokio::test]
    async fn a_parallel_batch_overlaps_yet_reports_in_model_order() {
        let gate = std::sync::Arc::new(Gate::new(2));
        let mut reader_a = StubTool::new("read_file");
        reader_a.parallel = true;
        reader_a.barrier = true;
        reader_a.gate = Some(gate.clone());
        let mut reader_b = StubTool::new("grep");
        reader_b.parallel = true;
        reader_b.barrier = true;
        reader_b.gate = Some(gate.clone());
        let reg = ToolRegistry::new(vec![Box::new(reader_a), Box::new(reader_b)]);
        let src = source(vec![
            StubSource::calls_for(
                "twee lezingen",
                &[("grep", json!({"file": "twee"})), ("read_file", json!({"file": "een"}))],
            ),
            StubSource::prose("klaar"),
        ]);
        let (outcome, sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        let LoopOutcome::Completed { steps, .. } = &outcome else { panic!("got {outcome:?}") };
        assert_eq!(gate.peak(), 2, "de calls hebben elkander werkelijk gepasseerd");
        assert_eq!(steps[0].calls[0].tool, "grep");
        assert_eq!(steps[0].results[0].output, "(grep twee)");
        assert_eq!(steps[0].results[1].output, "(read_file een)");
        let lines = sink.lines();
        let positions: Vec<usize> = ["toolcall item-1 grep", "toolcall item-2 read_file"]
            .iter()
            .map(|needle| {
                lines
                    .iter()
                    .position(|l| l.starts_with(needle))
                    .unwrap_or_else(|| panic!("missing {needle} in {lines:?}"))
            })
            .collect();
        assert!(positions[0] < positions[1], "de kaarten volgen het model: {lines:?}");
        let between = &lines[positions[0] + 1..positions[1]];
        assert!(
            between.iter().all(|l| l.starts_with("open toolcall item-2 ")),
            "geen vreemde rij tussen twee kaarten: {lines:?}"
        );
        let observations: Vec<&str> =
            outcome.messages().iter().filter(|m| m.role == "user").map(|m| m.content.as_str()).collect();
        assert_eq!(observations.len(), 2);
        assert!(observations[0].contains("`grep`"), "{}", observations[0]);
        assert!(observations[1].contains("`read_file`"), "{}", observations[1]);
    }

    #[tokio::test]
    async fn a_batch_larger_than_the_pool_finishes_every_call() {
        let mut reader = StubTool::new("read_file");
        reader.parallel = true;
        reader.delay = Some(std::time::Duration::from_millis(30));
        let reg = one(reader);
        let asks: Vec<(&str, Value)> = (1..=4).map(|n| ("read_file", json!({"file": format!("f{n}")}))).collect();
        let src = source(vec![StubSource::calls_for("vier keer", &asks), StubSource::prose("klaar")]);
        let (outcome, sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        let LoopOutcome::Completed { steps, .. } = &outcome else { panic!("got {outcome:?}") };
        assert_eq!(steps[0].results.len(), 4);
        assert_eq!(steps[0].results.iter().filter(|r| r.ok).count(), 4);
        assert_eq!(sink.count_closed("toolcall"), 4);
        assert_eq!(sink.count_opened("toolcall"), 4);
        let files: Vec<String> = steps[0].results.iter().map(|r| r.output.clone()).collect();
        assert_eq!(files, vec!["(read_file f1)", "(read_file f2)", "(read_file f3)", "(read_file f4)"]);
        let ids: Vec<String> = sink
            .lines()
            .into_iter()
            .filter(|l| l.starts_with("toolcall item-"))
            .map(|l| l.split_whitespace().nth(1).unwrap_or_default().to_string())
            .collect();
        assert_eq!(ids, vec!["item-1", "item-2", "item-3", "item-4"], "de kaarten volgen het model");
    }

    #[tokio::test]
    async fn a_sixteen_thousand_char_observation_keeps_the_head_and_tail() {
        let output = "y".repeat(CAP * 2);
        let mut big = StubToolWithOutput { inner: StubTool::new("read_file"), output };
        big.inner.parallel = true;
        let reg = ToolRegistry::new(vec![Box::new(big)]);
        let src = source(vec![
            StubSource::calls_for("grote uitvoer", &[("read_file", json!({"file": "groot"}))]),
            StubSource::prose("klaar"),
        ]);
        let (outcome, _sink) = drive(&reg, &src, &[Msg::user("vraag")], &ctx(), 4, |l| l).await;
        let obs = outcome.messages().iter().find(|m| m.role == "user").expect("observatie");
        assert!(obs.content.contains("output truncated"), "{}", &obs.content[..120]);
        assert!(obs.content.starts_with("Tool observation"), "kop blijft vooraan");
        assert!(obs.content.ends_with('y'), "staart blijft bewaard");
        assert!(obs.content.chars().count() <= CAP + 14, "ouder dan het plafond: {}", obs.content.chars().count());
    }

    struct StubToolWithOutput {
        inner: StubTool,
        output: String,
    }

    impl Tool for StubToolWithOutput {
        fn name(&self) -> &str {
            self.inner.name
        }
        fn description(&self) -> &str {
            "stub"
        }
        fn parameters(&self) -> Value {
            json!({"type": "object"})
        }
        fn item_kind(&self) -> ItemKind {
            self.inner.item
        }
        fn can_run_parallel(&self, _args: &Value, _ctx: &ToolContext) -> bool {
            self.inner.parallel
        }
        fn execute(&self, _args: &Value, _ctx: &ToolContext) -> ToolResult {
            ToolResult::ok(self.output.clone())
        }
    }

    #[test]
    fn given_an_elevated_command_card_when_the_project_opted_into_trust_then_the_card_says_trusted() {
        let source = StubSource::empty();
        let registry = ToolRegistry::new(vec![Box::new(crate::execute_tool::ExecuteTool::for_project(
            crate::git_tool::GitTool::read_only(),
        ))]);
        let loop_ = ToolLoop::new(&source, &registry, 1);
        let call = ToolCall {
            tool: "run_command".into(),
            arguments: serde_json::json!({"command": "./mvnw test", "elevated": true}),
            call_id: Some("call-1".into()),
            native_call: None,
        };
        let sink = RecordingSink::default();
        let mut ctx = ToolContext::for_folder("/", true, true, true);
        ctx.codex_mode = true;

        let card_state = |ctx: &ToolContext| {
            let run = LoopRun {
                history: &[],
                ctx,
                previous_response_id: None,
                image: None,
                on_delta: boxed(|_| {}),
                on_reasoning: boxed(|_| {}),
                on_message: Box::new(|_: &baudet_core::Msg| {}),
                sink: &sink,
            };
            (loop_.uses_codex_mode(&run, &call), loop_.trusted_elevated(&run, &call))
        };

        assert_eq!(card_state(&ctx), (true, false), "without the opt-in the card still says approval required");

        ctx.trust_elevated = true;
        assert_eq!(card_state(&ctx), (true, true), "with the opt-in the elevated card says trusted");
    }
}
