//! Local slash-command parsing.
//!
//! Commands are recognised before a prompt is submitted to the model and are
//! handled by the harness. The parser is provider-independent: it only turns
//! text into a [`ParsedCommand`]. Effects live in [`builtin`] and the agent
//! loop, which reports whether a command changes conversation state, persisted
//! session state, or runtime-only settings.

pub mod builtin;

/// A command the harness understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashCommand {
    /// Show available commands and what they change.
    Help,
    /// List saved sessions, or resume one when an id is given.
    Sessions,
    /// Summarize older conversation turns.
    Compact,
    /// Restore a conversation checkpoint (never filesystem state).
    Rewind,
    /// Clear the conversation.
    Clear,
    /// Toggle runtime diagnostics.
    Debug,
    /// Leave the interactive session.
    Exit,
}

/// A parsed slash command and its optional argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    /// Which command was requested.
    pub command: SlashCommand,
    /// Session id, checkpoint id, or other trailing argument.
    pub argument: Option<String>,
}

impl ParsedCommand {
    /// Parse input beginning with `/`.
    ///
    /// Returns a human-readable error for an unknown command so the loop can
    /// show it without sending the text to the model.
    pub fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        let Some(rest) = input.strip_prefix('/') else {
            return Err(format!("`{input}` is not a slash command"));
        };

        let mut parts = rest.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or_default();
        let argument = parts
            .next()
            .map(str::trim)
            .filter(|argument| !argument.is_empty())
            .map(str::to_string);

        let command = match name {
            "help" => SlashCommand::Help,
            "sessions" => SlashCommand::Sessions,
            "compact" => SlashCommand::Compact,
            "rewind" => SlashCommand::Rewind,
            "clear" => SlashCommand::Clear,
            "debug" => SlashCommand::Debug,
            "exit" | "quit" => SlashCommand::Exit,
            "" => return Err("missing command after `/`".to_string()),
            other => return Err(format!("unknown command `/{other}`; type /help")),
        };

        Ok(Self { command, argument })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_documented_command() {
        let cases = [
            ("/help", SlashCommand::Help),
            ("/sessions", SlashCommand::Sessions),
            ("/compact", SlashCommand::Compact),
            ("/rewind", SlashCommand::Rewind),
            ("/clear", SlashCommand::Clear),
            ("/debug", SlashCommand::Debug),
            ("/exit", SlashCommand::Exit),
            ("/quit", SlashCommand::Exit),
        ];
        for (input, expected) in cases {
            let parsed = ParsedCommand::parse(input).expect("parses");
            assert_eq!(parsed.command, expected, "{input}");
            assert!(parsed.argument.is_none(), "{input}");
        }
    }

    #[test]
    fn parses_optional_arguments() {
        let parsed = ParsedCommand::parse("/sessions  abc123 ").expect("parses");
        assert_eq!(parsed.command, SlashCommand::Sessions);
        assert_eq!(parsed.argument.as_deref(), Some("abc123"));

        let parsed = ParsedCommand::parse("/rewind 42").expect("parses");
        assert_eq!(parsed.argument.as_deref(), Some("42"));
    }

    #[test]
    fn rejects_unknown_and_empty_commands() {
        assert!(ParsedCommand::parse("/nope").is_err());
        assert!(ParsedCommand::parse("/").is_err());
        assert!(ParsedCommand::parse("hello").is_err());
    }
}
