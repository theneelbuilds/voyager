//! Request planning: system prompt assembly and model request construction.

use crate::providers::{ChatRequest, Message};
use crate::tools::ToolRegistry;

/// Build the system prompt from static instructions and dynamic context.
pub fn build_system_prompt(workspace_root: &str, tools: &ToolRegistry) -> String {
    let tool_names = tools.names().join(", ");
    format!(
        r#"You are a coding agent running in a terminal. You have access to these tools: {tool_names}.

Working directory: {workspace_root}

When the user asks you to do something, use the tools to accomplish the task. Follow these guidelines:

- Prefer reading files before writing or editing them.
- Make minimal, focused changes.
- Run commands to verify your changes (tests, builds, linting).
- If a tool fails, read the error and adapt.
- When you're done, summarize what you changed.
"#
    )
}

/// Construct a [`ChatRequest`] for the current conversation state.
pub fn build_request(
    messages: &[Message],
    tools: &ToolRegistry,
    temperature: Option<f32>,
) -> ChatRequest {
    let mut request = ChatRequest::new(messages.to_vec());
    request.tools = tools.specs();
    request.temperature = temperature;
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolRegistry;

    #[test]
    fn system_prompt_includes_workspace_and_tools() {
        let tools = ToolRegistry::with_builtin_tools();
        let prompt = build_system_prompt("/home/user/project", &tools);
        assert!(prompt.contains("/home/user/project"));
        assert!(prompt.contains("read_file"));
        assert!(prompt.contains("run_command"));
    }

    #[test]
    fn request_contains_messages_and_tools() {
        let tools = ToolRegistry::with_builtin_tools();
        let messages = vec![Message::user("hello")];
        let request = build_request(&messages, &tools, Some(0.2));
        assert_eq!(request.messages.len(), 1);
        assert!(!request.tools.is_empty());
        assert_eq!(request.temperature, Some(0.2));
    }
}
