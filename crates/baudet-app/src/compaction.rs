use baudet_core::{Msg, Turn};
use baudet_store::ContextLimits;

pub const SUMMARY_PROMPT: &str = "Summarise the conversation so work can continue after compaction. \
    Preserve the active user request, constraints, decisions, completed actions and their results, \
    and work still outstanding. Keep relevant file names, symbols and factual conclusions. \
    Be concise and omit commentary and preamble.";

pub(crate) fn summarize(
    backend: &dyn baudet_backend::Backend,
    model: Option<String>,
    source: &str,
    max_tokens: u32,
    cancelled: impl Fn() -> bool,
) -> Turn {
    let request = baudet_backend::SendRequest {
        system: SUMMARY_PROMPT.to_owned(),
        user_text: source.to_owned(),
        model,
        reasoning: Some(baudet_backend::openai::REASONING_NONE.to_owned()),
        max_output_tokens: Some(max_tokens),
        store: Some(false),
        ..Default::default()
    };
    crate::session::receive_turn(backend, request, cancelled, &mut |_| {}, &mut |_| {})
}

#[derive(Debug, PartialEq, Eq)]
pub enum CompactionOutcome {
    Compacted { summary: String, folded: usize },
    PartiallyCompacted { summary: String, folded: usize, remaining: usize, reason: String },
    NothingToFold,
    OversizedTurn { max_chars: usize },
    SummaryRefused(String),
}

pub struct CompactionPlan {
    pub keep_recent: usize,
    pub max_chars: usize,
    pub max_tokens: u32,
    pub retry_tokens: u32,
}

impl From<&ContextLimits> for CompactionPlan {
    fn from(limits: &ContextLimits) -> Self {
        let window = limits.context_window();
        let budget = limits.typed_budget().map_or(48_000, |tokens| tokens.saturating_mul(3));
        let max_tokens = window.map_or(4_096, |tokens| (tokens / 8).clamp(2_048, 8_192).min((tokens / 2).max(1)));
        let source = window.map_or(48_000, |tokens| {
            let prompt_tokens =
                (SUMMARY_PROMPT.len() as u32).div_ceil(3) + baudet_store::history::PER_TURN_OVERHEAD as u32 * 2;
            (tokens / 2).min(tokens.saturating_sub(max_tokens).saturating_sub(prompt_tokens)).saturating_mul(3)
        });
        let retry_tokens = window.map_or(max_tokens.saturating_mul(2), |tokens| {
            let prompt_tokens =
                (SUMMARY_PROMPT.len() as u32).div_ceil(3) + baudet_store::history::PER_TURN_OVERHEAD as u32 * 2;
            max_tokens
                .saturating_mul(2)
                .min(tokens.saturating_sub(prompt_tokens).saturating_sub(source / 3))
                .max(max_tokens)
        });
        Self {
            keep_recent: limits.keep_recent_messages,
            max_chars: 48_000.min(budget).min(source) as usize,
            max_tokens,
            retry_tokens,
        }
    }
}

const SUMMARY_PREFIX: &str = "(previous summary) ";

fn chars(text: &str) -> usize {
    text.chars().count()
}

fn message_cost(message: &Msg) -> usize {
    chars(&message.role) + chars(&message.content) + 4
}

fn source(summary: Option<&str>, messages: &[Msg]) -> String {
    let mut text = String::new();
    if let Some(summary) = summary {
        text.push_str(SUMMARY_PREFIX);
        text.push_str(summary);
        text.push_str("\n\n");
    }
    for message in messages {
        text.push_str(&message.role);
        text.push_str(": ");
        text.push_str(&message.content);
        text.push_str("\n\n");
    }
    text
}

fn summary_cost(summary: Option<&str>) -> usize {
    summary.map_or(0, |summary| SUMMARY_PREFIX.len() + chars(summary) + 2)
}

enum FoldStop {
    Refused(String),
    CutOff(String),
    NoRoom,
}

// "length" is the chat-completions word for a reply stopped by its own output cap.
fn output_limit_hit(reason: &str) -> bool {
    matches!(
        reason.trim().to_ascii_lowercase().as_str(),
        "max_output_tokens" | "max_tokens" | "output_limit" | "length"
    )
}

fn accepted(turn: Turn) -> Result<String, FoldStop> {
    let text = turn.text.trim();
    let cut_off = turn.incomplete_reason.as_deref().is_some_and(output_limit_hit)
        || turn.final_event.as_deref().is_some_and(output_limit_hit);
    if cut_off {
        return match text {
            "" => Err(FoldStop::CutOff("the reply stopped at its output limit".into())),
            text => Ok(text.to_owned()),
        };
    }
    if let Some(reason) = &turn.incomplete_reason {
        return Err(FoldStop::Refused(reason.clone()));
    }
    if !turn.completed() {
        return Err(FoldStop::Refused("missing successful completion event".into()));
    }
    if text.is_empty() {
        return Err(FoldStop::Refused("the model returned no summary text".into()));
    }
    Ok(text.to_owned())
}

// One retry with a larger cap: a summary cut off by its own output limit is a cap problem, not a
// refusal. The retry cap comes from the plan, so input, framing and reply still fit the window.
fn attempt(
    summarize: &mut impl FnMut(&str, u32) -> Result<Turn, String>,
    source: &str,
    cap: u32,
    retry: u32,
) -> Result<Result<String, FoldStop>, String> {
    let first = accepted(summarize(source, cap)?);
    let Err(FoldStop::CutOff(reason)) = first else { return Ok(first) };
    if retry <= cap {
        return Ok(Err(FoldStop::CutOff(reason)));
    }
    match accepted(summarize(source, retry)?) {
        Err(FoldStop::CutOff(_)) => Ok(Err(FoldStop::CutOff(reason))),
        other => Ok(other),
    }
}

pub struct Compactor;

impl Compactor {
    pub fn fold(
        plan: &CompactionPlan,
        messages: &[Msg],
        previous: Option<&str>,
        mut summarize: impl FnMut(&str, u32) -> Result<Turn, String>,
    ) -> Result<CompactionOutcome, String> {
        let mut remaining = &messages[..messages.len().saturating_sub(plan.keep_recent)];
        if remaining.is_empty() {
            return Ok(CompactionOutcome::NothingToFold);
        }
        let mut summary = previous.map(str::to_owned);
        let mut folded = 0;
        while let Some(first) = remaining.first() {
            let mut available = plan.max_chars.saturating_sub(summary_cost(summary.as_deref()));
            let count = remaining
                .iter()
                .take_while(|msg| {
                    let cost = message_cost(msg);
                    if cost > available {
                        return false;
                    }
                    available -= cost;
                    true
                })
                .count();
            let result = if count > 0 {
                attempt(
                    &mut summarize,
                    &source(summary.as_deref(), &remaining[..count]),
                    plan.max_tokens,
                    plan.retry_tokens,
                )
            } else {
                Self::fold_large(plan, first, summary.as_deref(), &mut summarize)
            };
            let reason = match result {
                Ok(Ok(next)) => {
                    summary = Some(next);
                    let count = count.max(1);
                    folded += count;
                    remaining = &remaining[count..];
                    continue;
                }
                Ok(Err(FoldStop::CutOff(reason))) if folded == 0 => {
                    return Ok(CompactionOutcome::SummaryRefused(reason));
                }
                Ok(Err(FoldStop::Refused(reason))) if folded == 0 => {
                    return Ok(CompactionOutcome::SummaryRefused(reason));
                }
                Ok(Err(FoldStop::NoRoom)) if folded == 0 => {
                    return Ok(CompactionOutcome::OversizedTurn { max_chars: plan.max_chars });
                }
                Err(err) if folded == 0 => return Err(err),
                Ok(Err(FoldStop::CutOff(reason))) | Ok(Err(FoldStop::Refused(reason))) | Err(reason) => reason,
                Ok(Err(FoldStop::NoRoom)) => "No room for the next message and its existing summary".into(),
            };
            return Ok(CompactionOutcome::PartiallyCompacted {
                summary: summary.expect("a successful fold has a summary"),
                folded,
                remaining: remaining.len(),
                reason,
            });
        }
        Ok(CompactionOutcome::Compacted { summary: summary.expect("a successful fold has a summary"), folded })
    }

    fn fold_large(
        plan: &CompactionPlan,
        message: &Msg,
        previous: Option<&str>,
        summarize: &mut impl FnMut(&str, u32) -> Result<Turn, String>,
    ) -> Result<Result<String, FoldStop>, String> {
        let mut text = message.content.as_str();
        let mut summary = previous.map(str::to_owned);
        if text.is_empty() {
            return Ok(Err(FoldStop::NoRoom));
        }
        // Commit a replacement summary only after every slice succeeds.
        while !text.is_empty() {
            let room = plan.max_chars.saturating_sub(summary_cost(summary.as_deref()) + chars(&message.role) + 4);
            if room == 0 {
                return Ok(Err(FoldStop::NoRoom));
            }
            let end = text.char_indices().nth(room).map_or(text.len(), |(end, _)| end);
            let piece = Msg::new(&message.role, &text[..end]);
            match attempt(summarize, &source(summary.as_deref(), &[piece]), plan.max_tokens, plan.retry_tokens)? {
                Ok(next) => summary = Some(next),
                Err(reason) => return Ok(Err(reason)),
            }
            text = &text[end..];
        }
        Ok(Ok(summary.expect("at least one slice was summarized")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_successful_batch_when_a_later_slice_is_refused_then_only_the_first_batch_is_compacted() {
        let messages = [Msg::user("short"), Msg::user("é".repeat(140)), Msg::user("recent")];
        let plan = CompactionPlan { keep_recent: 1, max_chars: 60, max_tokens: 512, retry_tokens: 1_024 };
        let mut calls = 0;
        let result = Compactor::fold(&plan, &messages, None, |source, _| {
            assert!(chars(source) <= 60);
            calls += 1;
            if calls == 3 {
                let mut refusal = Turn::text("partial");
                refusal.incomplete_reason = Some("model overloaded".into());
                Ok(refusal)
            } else {
                Ok(Turn::text(format!("summary {calls}")))
            }
        })
        .unwrap();
        assert_eq!(
            result,
            CompactionOutcome::PartiallyCompacted {
                summary: "summary 1".into(),
                folded: 1,
                remaining: 1,
                reason: "model overloaded".into(),
            }
        );
    }

    #[test]
    fn a_summary_cut_off_by_its_output_limit_is_retried_with_a_larger_cap_before_it_is_refused() {
        let plan = CompactionPlan { keep_recent: 1, max_chars: 100, max_tokens: 512, retry_tokens: 1_024 };
        let messages = [Msg::user("old"), Msg::user("recent")];
        let mut caps = Vec::new();
        let result = Compactor::fold(&plan, &messages, None, |_, cap| {
            caps.push(cap);
            let mut turn = Turn::text(if caps.len() == 1 { "" } else { "the facts worth keeping" });
            turn.incomplete_reason = Some("length".into());
            Ok(turn)
        })
        .unwrap();
        assert_eq!(
            result,
            CompactionOutcome::Compacted { summary: "the facts worth keeping".into(), folded: 1 },
            "a reply cut off by the output limit keeps its text"
        );
        assert_eq!(caps, vec![512, 1_024], "the retry asks for twice the cap");
    }

    #[test]
    fn given_a_small_context_window_when_planning_compaction_then_prompt_input_and_output_fit() {
        let limits = ContextLimits {
            learned_context_window: 2_000,
            ..ContextLimits::for_model("http://localhost", "unknown-model")
        };
        let plan = CompactionPlan::from(&limits);
        assert!(plan.max_chars > 0, "there is still room to summarize a message");
        assert!(
            (SUMMARY_PROMPT.len() + plan.max_chars).div_ceil(3)
                + baudet_store::history::PER_TURN_OVERHEAD * 2
                + plan.max_tokens as usize
                <= 2_000,
            "estimated input, framing, and reserved output must fit the known window"
        );
    }

    #[test]
    fn only_completed_nonempty_summaries_are_accepted() {
        let plan = CompactionPlan { keep_recent: 1, max_chars: 100, max_tokens: 512, retry_tokens: 1_024 };
        let messages = [Msg::user("old"), Msg::user("recent")];
        for response in [Turn::text(" "), Turn { final_event: None, ..Turn::text("looks complete") }] {
            assert!(matches!(
                Compactor::fold(&plan, &messages, None, |_, _| Ok(response.clone())),
                Ok(CompactionOutcome::SummaryRefused(_))
            ));
        }
        assert!(Compactor::fold(&plan, &messages, None, |_, _| Err("offline".into())).is_err());
    }
}
