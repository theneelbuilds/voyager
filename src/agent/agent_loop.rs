//! Agent execution loop: stream response, detect tool calls, validate, execute, repeat.
//!
//! The loop depends only on the provider-independent types in
//! [`crate::providers`] and reports progress through [`AgentUi`], so the runtime
//! can be embedded in a different front end or run without any output (tests
//! use a silent implementation).

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::agent::planner::{build_request, build_system_prompt};
use crate::agent::state::{Cancellation, Conversation};
use crate::config::Settings;
use crate::context::ContextManager;
use crate::permissions::{Permissions, Policy, TerminalConfirmer, Workspace};
use crate::providers::{Message, Provider, Role, StreamEvent, ToolCall};
use crate::sessions::{SessionRecorder, ToolExecution, now_secs};
use crate::tools::{ToolContext, ToolOutput, ToolRegistry};

/// Result of a single agent run.
#[derive(Debug)]
pub struct AgentResult {
    /// Final conversation state.
    pub conversation: Conversation,
    /// Whether the run completed normally (vs hit the iteration limit or was
    /// cancelled).
    pub completed: bool,
}

/// Progress sink used by the execution loop.
///
/// The runtime never writes to the terminal itself; front ends implement this
/// trait (or use [`SilentUi`]) so the loop stays terminal-independent.
pub trait AgentUi {
    /// Text streamed by the model.
    fn text_delta(&mut self, _text: &str) {}

    /// A tool call about to be executed.
    fn tool_call(&mut self, _call: &ToolCall) {}

    /// The result of a tool call.
    fn tool_result(&mut self, _call: &ToolCall, _output: &ToolOutput) {}

    /// The model produced a final answer.
    fn response_complete(&mut self) {}

    /// The iteration limit was reached.
    fn iteration_limit(&mut self, _max_iterations: u32) {}

    /// Cancellation stopped the run.
    fn cancelled(&mut self) {}
}

/// A UI that discards all progress events. Used by tests and embedders.
#[cfg(test)]
#[derive(Debug, Default, Clone, Copy)]
pub struct SilentUi;

#[cfg(test)]
impl AgentUi for SilentUi {}

/// Plain terminal output: streamed text and one line per tool call.
#[derive(Debug, Default)]
pub struct TerminalUi {
    streamed_text: bool,
}

impl TerminalUi {
    /// Create a terminal progress sink.
    pub fn new() -> Self {
        Self::default()
    }

    fn flush() {
        let _ = std::io::Write::flush(&mut std::io::stdout());
    }
}

impl AgentUi for TerminalUi {
    fn text_delta(&mut self, text: &str) {
        print!("{text}");
        self.streamed_text = true;
        Self::flush();
    }

    fn tool_call(&mut self, call: &ToolCall) {
        if self.streamed_text {
            println!();
            self.streamed_text = false;
        }
        println!("→ {}({})", call.name, one_line(&call.arguments, 160));
        Self::flush();
    }

    fn tool_result(&mut self, call: &ToolCall, output: &ToolOutput) {
        let marker = if output.is_error { "✗" } else { "✓" };
        println!("{marker} {}: {}", call.name, one_line(&output.content, 240));
        Self::flush();
    }

    fn response_complete(&mut self) {
        if self.streamed_text {
            println!();
            self.streamed_text = false;
        }
        Self::flush();
    }

    fn iteration_limit(&mut self, max_iterations: u32) {
        if self.streamed_text {
            println!();
            self.streamed_text = false;
        }
        eprintln!("iteration limit reached ({max_iterations}); stopping");
    }

    fn cancelled(&mut self) {
        if self.streamed_text {
            println!();
            self.streamed_text = false;
        }
        eprintln!("cancelled");
    }
}

/// Render the first `limit` characters of `text` on a single line.
fn one_line(text: &str, limit: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match single_line.char_indices().nth(limit) {
        Some((position, _)) => format!("{}…", &single_line[..position]),
        None => single_line,
    }
}

/// Run the agent loop against an existing provider.
pub async fn run_agent_with_provider(
    provider: &dyn Provider,
    settings: &Settings,
    workspace_root: &str,
    messages: Vec<Message>,
    mut session: Option<&mut SessionRecorder>,
    ui: &mut dyn AgentUi,
) -> Result<AgentResult> {
    let tools = ToolRegistry::with_builtin_tools();
    let workspace = Workspace::new(workspace_root)
        .with_context(|| format!("invalid workspace root {workspace_root}"))?;
    let base_prompt = build_system_prompt(&workspace.root().display().to_string(), &tools);
    let cwd = project_cwd(&workspace);
    let mut context = ContextManager::new(
        workspace.root(),
        &cwd,
        base_prompt,
        settings.max_context_tokens,
    );

    let mut conversation = Conversation::new(None, settings.max_iterations);
    conversation.messages = messages;
    context.refresh_system_message(&mut conversation.messages);

    if let Some(session) = session.as_deref_mut() {
        session.snapshot(&conversation.messages, None)?;
    }

    let permissions = build_permissions(settings);
    let ctx = ToolContext::new(workspace, permissions, conversation.cancellation.clone());

    let interrupt = spawn_interrupt(conversation.cancellation.clone());
    let outcome = run_loop(
        provider,
        &tools,
        &mut conversation,
        &mut context,
        &ctx,
        session,
        ui,
    )
    .await;
    interrupt.abort();
    let completed = outcome?;

    Ok(AgentResult {
        conversation,
        completed,
    })
}

/// The current directory when it is inside the workspace, otherwise its root.
fn project_cwd(workspace: &Workspace) -> std::path::PathBuf {
    std::env::current_dir()
        .ok()
        .filter(|dir| dir.starts_with(workspace.root()))
        .unwrap_or_else(|| workspace.root().to_path_buf())
}

/// Cancel the run when the user presses Ctrl+C.
fn spawn_interrupt(cancellation: Cancellation) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancellation.cancel();
        }
    })
}

/// Build the permission gate from settings.
fn build_permissions(settings: &Settings) -> Arc<Permissions> {
    let policy = Policy::with_overrides(
        false,
        settings.default_permission,
        settings.permissions.clone(),
    )
    .with_auto_approve(settings.auto_approve);
    Arc::new(Permissions::new(policy, Arc::new(TerminalConfirmer)))
}

/// Execute the main agent loop.
async fn run_loop(
    provider: &dyn Provider,
    tools: &ToolRegistry,
    conversation: &mut Conversation,
    context: &mut ContextManager,
    ctx: &ToolContext,
    mut session: Option<&mut SessionRecorder>,
    ui: &mut dyn AgentUi,
) -> Result<bool> {
    while conversation.can_continue() {
        if conversation.cancellation.is_cancelled() {
            ui.cancelled();
            return Ok(false);
        }
        conversation.next_iteration();

        context
            .prepare_messages(provider, &mut conversation.messages)
            .await?;
        let request = build_request(&conversation.messages, tools, None);
        let mut events = provider
            .chat_stream(request)
            .await
            .context("model request failed")?;

        let mut pending_calls: BTreeMap<usize, ToolCall> = BTreeMap::new();
        let mut accumulated_text = String::new();

        loop {
            let event = tokio::select! {
                biased;
                _ = conversation.cancellation.cancelled() => {
                    ui.cancelled();
                    return Ok(false);
                }
                event = events.recv() => event,
            };

            match event {
                None => break,
                Some(Err(error)) => {
                    return Err(error).context("model stream failed");
                }
                Some(Ok(StreamEvent::TextDelta(text))) => {
                    ui.text_delta(&text);
                    accumulated_text.push_str(&text);
                }
                Some(Ok(StreamEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments,
                })) => {
                    let call = pending_calls.entry(index).or_insert_with(|| ToolCall {
                        id: format!("call_{index}"),
                        name: String::new(),
                        arguments: String::new(),
                    });
                    if let Some(id) = id.filter(|id| !id.is_empty()) {
                        call.id = id;
                    }
                    if let Some(name) = name.filter(|name| !name.is_empty()) {
                        call.name = name;
                    }
                    if let Some(arguments) = arguments {
                        call.arguments.push_str(&arguments);
                    }
                }
                Some(Ok(StreamEvent::Done)) => break,
                Some(Ok(StreamEvent::Error { message })) => {
                    anyhow::bail!("provider stream error: {message}");
                }
            }
        }

        let assistant_message = if pending_calls.is_empty() {
            Message::assistant(accumulated_text)
        } else {
            Message::tool_calls(accumulated_text, pending_calls.values().cloned().collect())
        };
        conversation.add_message(assistant_message);
        if let Some(session) = session.as_deref_mut() {
            session.snapshot(&conversation.messages, None)?;
        }

        if pending_calls.is_empty() {
            ui.response_complete();
            return Ok(true);
        }

        for call in pending_calls.values() {
            context.before_tool(call, &ctx.workspace);
            ui.tool_call(call);
            let output = tools.execute(call, ctx).await;
            ui.tool_result(call, &output);
            conversation.add_message(Message::tool(&call.id, output.content.clone()));
            if let Some(session) = session.as_deref_mut() {
                let execution = ToolExecution {
                    tool: call.name.clone(),
                    arguments: call.arguments.clone(),
                    result: output.content,
                    is_error: output.is_error,
                    timestamp: now_secs(),
                };
                session.snapshot(&conversation.messages, Some(execution))?;
            }
        }
    }

    ui.iteration_limit(conversation.max_iterations);
    Ok(false)
}

/// One-shot convenience: run a single prompt and return the final text response.
pub async fn run_once_with_provider(
    provider: &dyn Provider,
    settings: &Settings,
    workspace_root: &str,
    prompt: &str,
    session: Option<&mut SessionRecorder>,
    ui: &mut dyn AgentUi,
) -> Result<String> {
    let messages = vec![Message::user(prompt)];
    let result =
        run_agent_with_provider(provider, settings, workspace_root, messages, session, ui).await?;
    Ok(extract_final_text(&result))
}

/// Return the last assistant message from a run.
pub fn extract_final_text(result: &AgentResult) -> String {
    if !result.completed {
        tracing::debug!("agent run stopped before producing a final answer");
    }
    result
        .conversation
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant && message.tool_calls.is_empty())
        .map(|message| message.content.clone())
        .unwrap_or_default()
}

/// Run an interactive session, reading prompts from stdin.
pub async fn run_interactive(
    provider: &dyn Provider,
    settings: &Settings,
    workspace_root: &str,
    mut session: Option<&mut SessionRecorder>,
) -> Result<()> {
    let tools = ToolRegistry::with_builtin_tools();
    let workspace = Workspace::new(workspace_root)
        .with_context(|| format!("invalid workspace root {workspace_root}"))?;
    let base_prompt = build_system_prompt(&workspace.root().display().to_string(), &tools);
    let cwd = project_cwd(&workspace);
    let mut context = ContextManager::new(
        workspace.root(),
        &cwd,
        base_prompt,
        settings.max_context_tokens,
    );

    let mut conversation = Conversation::new(None, settings.max_iterations);
    if let Some(session) = session.as_ref() {
        conversation.messages = session.messages();
    }
    context.refresh_system_message(&mut conversation.messages);

    let permissions = build_permissions(settings);
    let interrupt = spawn_interrupt(conversation.cancellation.clone());
    let mut ui = TerminalUi::new();
    let mut stdin = BufReader::new(tokio::io::stdin());

    println!("Interactive mode. Type /help for commands, /exit to quit.");

    loop {
        print!("\n> ");
        let _ = tokio::io::stdout().flush().await;
        let mut input = String::new();
        match stdin.read_line(&mut input).await {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(_) => break,
        }
        let input = input.trim();
        if input.is_empty() {
            continue;
        }

        if input.starts_with('/') {
            match handle_slash_command(input, &mut conversation) {
                Ok(true) => continue,
                Ok(false) => break,
                Err(error) => {
                    eprintln!("command error: {error}");
                    continue;
                }
            }
        }

        conversation.reset_iterations();
        conversation.add_message(Message::user(input));
        if let Some(session) = session.as_deref_mut() {
            session.snapshot(&conversation.messages, None)?;
        }

        let ctx = ToolContext::new(
            workspace.clone(),
            permissions.clone(),
            conversation.cancellation.clone(),
        );

        run_loop(
            provider,
            &tools,
            &mut conversation,
            &mut context,
            &ctx,
            session.as_deref_mut(),
            &mut ui,
        )
        .await?;
        if conversation.cancellation.is_cancelled() {
            break;
        }
    }

    interrupt.abort();
    println!("\nGoodbye!");
    Ok(())
}

/// Handle built-in slash commands. Returns `false` when the session should end.
fn handle_slash_command(input: &str, conversation: &mut Conversation) -> Result<bool> {
    match input {
        "/help" => {
            println!("Available commands:");
            println!("  /help     Show this help");
            println!("  /clear    Clear the conversation (does not undo file changes)");
            println!("  /exit     Exit the agent");
            println!("  /quit     Exit the agent");
            Ok(true)
        }
        "/clear" => {
            let system = conversation
                .messages
                .iter()
                .find(|message| message.role == Role::System)
                .cloned();
            conversation.messages.clear();
            if let Some(system) = system {
                conversation.add_message(system);
            }
            conversation.reset_iterations();
            println!("Conversation cleared. File changes are not reverted.");
            Ok(true)
        }
        "/exit" | "/quit" => Ok(false),
        _ => {
            eprintln!("Unknown command: {input}. Type /help for available commands.");
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::state::Cancellation;
    use crate::permissions::policy::ConfirmFuture;
    use crate::permissions::{Confirmer, Decision};
    use crate::providers::mock::MockProvider;
    use crate::test_support::TempDir;

    fn test_settings() -> Settings {
        Settings::default()
    }

    struct NeverConfirmed;

    impl Confirmer for NeverConfirmed {
        fn confirm<'a>(&'a self, _tool: &'a str, _preview: &'a str) -> ConfirmFuture<'a> {
            Box::pin(async { false })
        }
    }

    fn test_context(dir: &TempDir) -> ToolContext {
        let workspace = Workspace::new(dir.path()).expect("workspace");
        let policy = Policy::conservative().with_auto_approve(true);
        let permissions = Arc::new(Permissions::new(policy, Arc::new(NeverConfirmed)));
        ToolContext::new(workspace, permissions, Cancellation::new())
    }

    fn denying_context(dir: &TempDir) -> ToolContext {
        let workspace = Workspace::new(dir.path()).expect("workspace");
        let policy = Policy::conservative();
        assert_eq!(policy.decision("write_file"), Decision::Ask);
        let permissions = Arc::new(Permissions::new(policy, Arc::new(NeverConfirmed)));
        ToolContext::new(workspace, permissions, Cancellation::new())
    }

    fn new_conversation(max_iterations: u32) -> Conversation {
        let mut conversation = Conversation::new(None, max_iterations);
        conversation.add_message(Message::user("go"));
        conversation
    }

    async fn run_test_loop(
        provider: &dyn Provider,
        tools: &ToolRegistry,
        conversation: &mut Conversation,
        ctx: &ToolContext,
        dir: &TempDir,
    ) -> Result<bool> {
        let mut context = ContextManager::new(
            dir.path(),
            dir.path(),
            "test system prompt".to_string(),
            100_000,
        );
        run_loop(
            provider,
            tools,
            conversation,
            &mut context,
            ctx,
            None,
            &mut SilentUi,
        )
        .await
    }

    #[tokio::test]
    async fn agent_loop_completes_without_tools() {
        let provider = MockProvider::text("Done.");
        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let dir = TempDir::new("agent-loop");
        let ctx = test_context(&dir);

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(completed);
        assert_eq!(conversation.messages.len(), 3);
        assert_eq!(conversation.messages[0].role, Role::System);
        assert_eq!(conversation.messages[2].role, Role::Assistant);
        assert_eq!(conversation.messages[2].content, "Done.");
    }

    #[tokio::test]
    async fn agent_loop_executes_tool_and_continues() {
        let dir = TempDir::new("tool-execution");
        dir.write("a.txt", "hello world");

        let provider = MockProvider::turns(vec![
            vec![
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".to_string()),
                    name: Some("read_file".to_string()),
                    arguments: Some("{\"path\":\"a.txt\"}".to_string()),
                },
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::TextDelta("The file contains hello world".to_string()),
                StreamEvent::Done,
            ],
        ]);

        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let ctx = test_context(&dir);

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(completed);
        assert_eq!(conversation.messages.len(), 5);
        assert_eq!(conversation.messages[2].role, Role::Assistant);
        assert_eq!(conversation.messages[3].role, Role::Tool);
        assert!(conversation.messages[3].content.contains("hello world"));
        assert_eq!(conversation.messages[4].role, Role::Assistant);
    }

    #[tokio::test]
    async fn agent_loop_respects_iteration_limit() {
        let provider = MockProvider::new(vec![
            StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                arguments: Some("{\"path\":\"a.txt\"}".to_string()),
            },
            StreamEvent::Done,
        ]);

        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(1);
        let dir = TempDir::new("iter-limit");
        let ctx = test_context(&dir);

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(!completed);
        assert_eq!(conversation.iterations, 1);
    }

    #[tokio::test]
    async fn agent_loop_handles_malformed_tool_args() {
        let dir = TempDir::new("malformed-args");
        let provider = MockProvider::turns(vec![
            vec![
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".to_string()),
                    name: Some("read_file".to_string()),
                    arguments: Some("{not json}".to_string()),
                },
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::TextDelta("I could not read the file".to_string()),
                StreamEvent::Done,
            ],
        ]);

        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let ctx = test_context(&dir);

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(completed);
        let tool_message = &conversation.messages[3];
        assert_eq!(tool_message.role, Role::Tool);
        assert!(tool_message.content.contains("not valid JSON"));
    }

    #[tokio::test]
    async fn agent_loop_handles_multiple_tool_calls_in_one_turn() {
        let dir = TempDir::new("multi-tool");
        dir.write("a.txt", "file a");
        dir.write("b.txt", "file b");

        let provider = MockProvider::turns(vec![
            vec![
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".to_string()),
                    name: Some("read_file".to_string()),
                    arguments: Some("{\"path\":\"a.txt\"}".to_string()),
                },
                StreamEvent::ToolCallDelta {
                    index: 1,
                    id: Some("call_2".to_string()),
                    name: Some("read_file".to_string()),
                    arguments: Some("{\"path\":\"b.txt\"}".to_string()),
                },
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::TextDelta("Both files read".to_string()),
                StreamEvent::Done,
            ],
        ]);

        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let ctx = test_context(&dir);

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(completed);
        let tool_results: Vec<_> = conversation
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect();
        assert_eq!(tool_results.len(), 2);
        assert!(tool_results[0].content.contains("file a"));
        assert!(tool_results[1].content.contains("file b"));
    }

    #[tokio::test]
    async fn permission_denial_is_reported_to_the_model() {
        let dir = TempDir::new("agent-denied");
        let provider = MockProvider::turns(vec![
            vec![
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".to_string()),
                    name: Some("write_file".to_string()),
                    arguments: Some(r#"{"path":"a.txt","content":"x"}"#.to_string()),
                },
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::TextDelta("Could not write the file".to_string()),
                StreamEvent::Done,
            ],
        ]);

        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let ctx = denying_context(&dir);

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(completed);
        let tool_message = &conversation.messages[3];
        assert_eq!(tool_message.role, Role::Tool);
        assert!(tool_message.content.contains("permission denied"));
        assert!(!dir.path().join("a.txt").exists());
    }

    #[tokio::test]
    async fn workspace_escape_is_reported_to_the_model() {
        let dir = TempDir::new("agent-escape");
        let provider = MockProvider::turns(vec![
            vec![
                StreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".to_string()),
                    name: Some("read_file".to_string()),
                    arguments: Some("{\"path\":\"../../etc/passwd\"}".to_string()),
                },
                StreamEvent::Done,
            ],
            vec![
                StreamEvent::TextDelta("That path is outside the workspace".to_string()),
                StreamEvent::Done,
            ],
        ]);

        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let ctx = test_context(&dir);

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(completed);
        let tool_message = &conversation.messages[3];
        assert_eq!(tool_message.role, Role::Tool);
        assert!(tool_message.content.contains("outside the workspace"));
    }

    #[tokio::test]
    async fn cancellation_before_the_loop_stops_execution() {
        let provider = MockProvider::new(vec![
            StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                arguments: Some("{\"path\":\"a.txt\"}".to_string()),
            },
            StreamEvent::Done,
        ]);

        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let dir = TempDir::new("cancelled");
        let ctx = test_context(&dir);
        conversation.cancellation.cancel();

        let completed = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect("loop runs");

        assert!(!completed);
        assert_eq!(conversation.messages.len(), 1);
        assert_eq!(conversation.iterations, 0);
    }

    #[tokio::test]
    async fn model_errors_are_returned_not_panicked() {
        let provider = MockProvider::new(vec![StreamEvent::Error {
            message: "rate limited".to_string(),
        }]);
        let tools = ToolRegistry::with_builtin_tools();
        let mut conversation = new_conversation(5);
        let dir = TempDir::new("model-error");
        let ctx = test_context(&dir);

        let error = run_test_loop(&provider, &tools, &mut conversation, &ctx, &dir)
            .await
            .expect_err("model error propagates");
        assert!(error.to_string().contains("rate limited"));
    }

    #[tokio::test]
    async fn run_once_returns_the_final_assistant_text() {
        let dir = TempDir::new("run-once");
        let provider = MockProvider::text("all done");
        let settings = test_settings();

        let response = run_once_with_provider(
            &provider,
            &settings,
            &dir.path().display().to_string(),
            "hello",
            None,
            &mut SilentUi,
        )
        .await
        .expect("run succeeds");

        assert_eq!(response, "all done");
    }
}
