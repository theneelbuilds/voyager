//! Token budgeting and conversation compaction.
//!
//! Token counts are estimated cheaply (characters / 4) instead of pulling in a
//! tokenizer. When a request would exceed the budget, the manager first trims
//! obsolete tool output, then summarizes older turns through the model. The
//! summary prompt explicitly preserves goals, constraints, decisions, and file
//! or tool state. If the model is unavailable, a deterministic fallback summary
//! keeps the same key facts instead of failing the run.

use std::collections::BTreeSet;

use anyhow::Result;

use crate::providers::{ChatRequest, Message, Provider, Role, StreamEvent};

/// Approximate per-message overhead (role marker and separators).
const MESSAGE_OVERHEAD_TOKENS: usize = 4;
/// Tool results kept verbatim when trimming obsolete output.
pub const DEFAULT_KEEP_RECENT_TOOL_RESULTS: usize = 3;
/// Recent messages kept verbatim when compacting older turns.
pub const DEFAULT_KEEP_RECENT_MESSAGES: usize = 6;
/// Tool output shorter than this is not worth trimming.
const MIN_TRIMMABLE_TOOL_CHARS: usize = 240;
/// Maximum characters of a single message included in a summary transcript.
const TRANSCRIPT_MESSAGE_CHARS: usize = 1_200;

/// Estimate the number of tokens in `text` as `ceil(chars / 4)`.
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// Estimate the tokens used by a single message, including tool calls.
pub fn estimate_message_tokens(message: &Message) -> usize {
    let mut tokens = estimate_tokens(&message.content) + MESSAGE_OVERHEAD_TOKENS;
    for call in &message.tool_calls {
        tokens += estimate_tokens(&call.name);
        tokens += estimate_tokens(&call.arguments);
    }
    tokens
}

/// Estimate the tokens used by a whole conversation.
pub fn estimate_messages_tokens(messages: &[Message]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

/// Result of trimming tool output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrimOutcome {
    /// Estimated tokens remaining after trimming.
    pub tokens: usize,
    /// Whether at least one tool output was trimmed.
    pub changed: bool,
}

/// Replace the oldest tool outputs with a short placeholder.
///
/// The most recent `keep_recent` tool messages are never touched because the
/// model usually needs them to continue the task. Trimming stops as soon as the
/// conversation fits within `budget_tokens`.
pub fn trim_tool_outputs(
    messages: &mut [Message],
    budget_tokens: usize,
    keep_recent: usize,
) -> TrimOutcome {
    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == Role::Tool)
        .map(|(index, _)| index)
        .collect();

    let trim_until = tool_indices.len().saturating_sub(keep_recent);
    let mut changed = false;

    for &index in &tool_indices[..trim_until] {
        if estimate_messages_tokens(messages) <= budget_tokens {
            break;
        }
        let content = &messages[index].content;
        if content.chars().count() <= MIN_TRIMMABLE_TOOL_CHARS {
            continue;
        }
        messages[index].content = omission_marker(content);
        changed = true;
    }

    TrimOutcome {
        tokens: estimate_messages_tokens(messages),
        changed,
    }
}

fn omission_marker(content: &str) -> String {
    let first_line = content.lines().next().unwrap_or_default().trim();
    let preview: String = first_line.chars().take(80).collect();
    format!("[earlier tool output omitted to save context; began with: {preview}]")
}

/// Summarize older turns so the conversation fits within `budget_tokens`.
///
/// The leading system message and the most recent `keep_recent` messages are
/// preserved. Everything before them is replaced by a single summary message.
/// If the conversation is already within budget it is returned unchanged.
pub async fn compact(
    provider: &dyn Provider,
    messages: Vec<Message>,
    budget_tokens: usize,
    keep_recent: usize,
) -> Result<Vec<Message>> {
    compact_inner(provider, messages, budget_tokens, keep_recent, false).await
}

/// Compact even when the conversation is already inside the budget.
///
/// Used by the explicit `/compact` command, where the user asked for a summary
/// regardless of the current size.
pub async fn compact_forced(
    provider: &dyn Provider,
    messages: Vec<Message>,
    budget_tokens: usize,
    keep_recent: usize,
) -> Result<Vec<Message>> {
    compact_inner(provider, messages, budget_tokens, keep_recent, true).await
}

async fn compact_inner(
    provider: &dyn Provider,
    messages: Vec<Message>,
    budget_tokens: usize,
    keep_recent: usize,
    force: bool,
) -> Result<Vec<Message>> {
    if !force && estimate_messages_tokens(&messages) <= budget_tokens {
        return Ok(messages);
    }

    let (system, rest) = split_system(messages);
    if rest.len() <= keep_recent {
        return Ok(enforce_budget(system, rest, budget_tokens));
    }

    // Do not split a tool-call group: never start the retained tail with a
    // tool result whose assistant tool-call message would be summarized away.
    let mut split = rest.len() - keep_recent;
    while split > 0 && rest[split].role == Role::Tool {
        split -= 1;
    }
    if split == 0 {
        return Ok(enforce_budget(system, rest, budget_tokens));
    }

    let older = &rest[..split];
    let recent = rest[split..].to_vec();
    let summary = summarize(provider, older).await;

    let mut compacted = Vec::with_capacity(recent.len() + 2);
    if let Some(system) = system {
        compacted.push(system);
    }
    compacted.push(Message::system(format!(
        "# Summary of earlier conversation\n{summary}"
    )));
    compacted.extend(recent);

    if estimate_messages_tokens(&compacted) > budget_tokens {
        trim_tool_outputs(&mut compacted, budget_tokens, 0);
    }
    Ok(enforce_budget_vec(compacted, budget_tokens))
}

fn split_system(mut messages: Vec<Message>) -> (Option<Message>, Vec<Message>) {
    if messages
        .first()
        .is_some_and(|message| message.role == Role::System)
    {
        let system = messages.remove(0);
        (Some(system), messages)
    } else {
        (None, messages)
    }
}

/// Ask the model for a summary, falling back to a deterministic one on failure.
async fn summarize(provider: &dyn Provider, older: &[Message]) -> String {
    let transcript = render_transcript(older);
    let request = ChatRequest::new(vec![
        Message::system(
            "You compact coding-agent conversations. Summarize faithfully and concisely. \
             Preserve the task goals, constraints, decisions, relevant file paths, commands, \
             errors, and the state of tools and files.",
        ),
        Message::user(format!(
            "Summarize the earlier part of this coding session in under 400 words. \
             Keep concrete file paths, commands, errors, and decisions.\n\n{transcript}"
        )),
    ]);

    let Ok(mut events) = provider.chat_stream(request).await else {
        return fallback_summary(older);
    };

    let mut summary = String::new();
    while let Some(event) = events.recv().await {
        match event {
            Ok(StreamEvent::TextDelta(text)) => summary.push_str(&text),
            Ok(StreamEvent::Done) | Ok(StreamEvent::Error { .. }) | Err(_) => break,
            Ok(StreamEvent::ToolCallDelta { .. }) => {}
        }
    }

    if summary.trim().is_empty() {
        fallback_summary(older)
    } else {
        summary.trim().to_string()
    }
}

fn render_transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        let role = match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        out.push_str(role);
        out.push_str(": ");
        out.push_str(&clip_text(&message.content, TRANSCRIPT_MESSAGE_CHARS));
        out.push('\n');
        for call in &message.tool_calls {
            out.push_str("  -> ");
            out.push_str(&call.name);
            out.push('(');
            out.push_str(&clip_text(&call.arguments, 400));
            out.push_str(")\n");
        }
    }
    out
}

/// Deterministic summary used when the model cannot produce one.
fn fallback_summary(older: &[Message]) -> String {
    let mut goals = Vec::new();
    let mut files = BTreeSet::new();
    let mut tools = BTreeSet::new();

    for message in older {
        if message.role == Role::User {
            goals.push(one_line(&message.content, 160));
        }
        for call in &message.tool_calls {
            tools.insert(call.name.clone());
            if matches!(call.name.as_str(), "read_file" | "write_file" | "edit_file")
                && let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments)
                && let Some(path) = args.get("path").and_then(|value| value.as_str())
            {
                files.insert(path.to_string());
            }
        }
    }

    let mut summary = String::from("Session summary (model unavailable):\n");
    if let Some(first) = goals.first() {
        summary.push_str("- Goal: ");
        summary.push_str(first);
        summary.push('\n');
    }
    if goals.len() > 1 {
        summary.push_str("- Later requests: ");
        summary.push_str(&goals[1..].join("; "));
        summary.push('\n');
    }
    if !tools.is_empty() {
        summary.push_str("- Tools used: ");
        summary.push_str(&tools.into_iter().collect::<Vec<_>>().join(", "));
        summary.push('\n');
    }
    if !files.is_empty() {
        summary.push_str("- Files touched: ");
        summary.push_str(&files.into_iter().collect::<Vec<_>>().join(", "));
        summary.push('\n');
    }
    summary
}

/// Trim tool output and drop the oldest messages until the budget is met.
fn enforce_budget(system: Option<Message>, mut rest: Vec<Message>, budget: usize) -> Vec<Message> {
    trim_tool_outputs(&mut rest, budget, 0);

    let system_tokens = system
        .as_ref()
        .map(estimate_message_tokens)
        .unwrap_or_default();
    let mut total = system_tokens + estimate_messages_tokens(&rest);

    while total > budget && rest.len() > 1 {
        let removed = rest.remove(0);
        total = total.saturating_sub(estimate_message_tokens(&removed));
    }

    let mut messages = Vec::with_capacity(rest.len() + 1);
    if let Some(system) = system {
        messages.push(system);
    }
    messages.extend(rest);
    messages
}

/// Drop the oldest non-system messages until the budget is met, always keeping
/// the final message so the model has something to answer.
fn enforce_budget_vec(mut messages: Vec<Message>, budget: usize) -> Vec<Message> {
    let mut total = estimate_messages_tokens(&messages);
    while total > budget {
        let Some(index) = messages
            .iter()
            .position(|message| message.role != Role::System)
        else {
            break;
        };
        if index + 1 >= messages.len() {
            break;
        }
        let removed = messages.remove(index);
        total = total.saturating_sub(estimate_message_tokens(&removed));
    }
    messages
}

fn clip_text(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let clipped: String = text.chars().take(limit).collect();
    format!("{clipped}…")
}

fn one_line(text: &str, limit: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_text(&single_line, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::ToolCall;
    use crate::providers::mock::MockProvider;

    fn tool_message(content: &str) -> Message {
        Message::tool("call_1", content)
    }

    #[test]
    fn token_estimate_rounds_up() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abc"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
    }

    #[test]
    fn trims_old_tool_output_but_keeps_recent_results() {
        let large = "x".repeat(2_000);
        let mut messages = vec![
            Message::system("system"),
            tool_message(&large),
            tool_message(&large),
            tool_message(&large),
            Message::assistant("done"),
        ];

        let recent = messages[3].content.clone();
        let before = estimate_messages_tokens(&messages);
        let outcome = trim_tool_outputs(&mut messages, 100, 1);

        assert!(outcome.changed);
        assert!(messages[1].content.contains("omitted"));
        assert!(messages[2].content.contains("omitted"));
        assert_eq!(
            messages[3].content, recent,
            "most recent tool result is kept"
        );
        assert!(outcome.tokens < before);
    }

    #[test]
    fn trimming_is_a_noop_within_budget() {
        let mut messages = vec![tool_message(&"x".repeat(2_000))];
        let before = estimate_messages_tokens(&messages);
        let outcome = trim_tool_outputs(&mut messages, 10_000, 0);
        assert!(!outcome.changed);
        assert_eq!(outcome.tokens, before);
    }

    #[tokio::test]
    async fn compaction_preserves_goal_decisions_and_recent_turns() {
        let provider = MockProvider::text(
            "Goal: fix the failing tests. Constraint: keep dependencies minimal. \
             Decision: store sessions as JSON. Files: src/lib.rs.",
        );

        let mut messages = vec![Message::system("You are a coding agent.")];
        messages.push(Message::user("Fix the failing tests"));
        messages.push(Message::tool_calls(
            "",
            vec![ToolCall {
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                arguments: r#"{"path":"src/lib.rs"}"#.to_string(),
            }],
        ));
        messages.push(tool_message("fn main() {}"));
        for index in 0..12 {
            messages.push(Message::user(format!(
                "filler message {index} {}",
                "y".repeat(400)
            )));
        }
        messages.push(Message::assistant("final answer"));

        let original_len = messages.len();
        let compacted = compact(&provider, messages, 500, 3)
            .await
            .expect("compaction succeeds");

        assert!(compacted.len() < original_len);
        assert_eq!(compacted[0].role, Role::System);
        assert!(compacted[0].content.contains("coding agent"));
        assert_eq!(compacted[1].role, Role::System);
        assert!(compacted[1].content.contains("Summary"));
        assert!(compacted[1].content.contains("fix the failing tests"));
        assert!(compacted[1].content.contains("JSON"));
        assert!(compacted[1].content.contains("src/lib.rs"));
        assert_eq!(
            compacted.last().map(|message| message.content.as_str()),
            Some("final answer")
        );
    }

    #[tokio::test]
    async fn compaction_falls_back_when_the_model_fails() {
        let provider = MockProvider::new(vec![StreamEvent::Error {
            message: "rate limited".to_string(),
        }]);

        let mut messages = vec![Message::system("system")];
        messages.push(Message::user("Add session resume"));
        messages.push(Message::tool_calls(
            "",
            vec![ToolCall {
                id: "call_1".to_string(),
                name: "write_file".to_string(),
                arguments: r#"{"path":"src/sessions/storage.rs","content":""}"#.to_string(),
            }],
        ));
        for index in 0..10 {
            messages.push(Message::user(format!("filler {index} {}", "z".repeat(500))));
        }

        let compacted = compact(&provider, messages, 400, 2)
            .await
            .expect("compaction succeeds");

        let summary = compacted
            .iter()
            .find(|message| message.content.contains("Summary"))
            .expect("summary message");
        assert!(summary.content.contains("Add session resume"));
        assert!(summary.content.contains("src/sessions/storage.rs"));
        assert!(summary.content.contains("write_file"));
    }
}
