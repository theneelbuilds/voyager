//! Local command handling.
//!
//! Commands never reach the model. The handler reports an [`CommandAction`]
//! when the agent loop has to do work that needs the provider, session store,
//! or checkpoint store; everything else is settled here.
//!
//! State semantics are documented in [`help_text`] and repeated in the messages
//! the handler prints, because a conversation rewind must never be mistaken for
//! a filesystem rollback.

use crate::agent::state::Conversation;
use crate::providers::Role;

use super::{ParsedCommand, SlashCommand};

/// What the agent loop should do after a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandAction {
    /// Keep the interactive session running.
    Continue,
    /// Leave the interactive session.
    Exit,
    /// List saved sessions, or resume the given one.
    Sessions(Option<String>),
    /// Compact the conversation.
    Compact,
    /// List checkpoints, or rewind to the given one.
    Rewind(Option<String>),
}

/// A command's action plus any text to show the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    /// What the loop should do next.
    pub action: CommandAction,
    /// Message to print, if any.
    pub message: Option<String>,
}

impl CommandOutcome {
    fn message(action: CommandAction, message: impl Into<String>) -> Self {
        Self {
            action,
            message: Some(message.into()),
        }
    }

    fn action(action: CommandAction) -> Self {
        Self {
            action,
            message: None,
        }
    }
}

/// Help text shared by `/help` and documentation.
///
/// Each line states whether the command changes only conversation state,
/// persisted session state, or runtime settings.
pub fn help_text() -> String {
    [
        "Available commands (handled locally; never sent to the model):",
        "  /help              Show this help.                          State: none",
        "  /sessions [ID]     List saved sessions or resume one.       State: conversation; loads a persisted session",
        "  /compact           Summarize older conversation turns.      State: conversation; autosaved on the next snapshot",
        "  /rewind [ID]       Restore a conversation checkpoint.       State: conversation only; files and shell effects are NOT undone",
        "  /clear             Clear the conversation.                  State: conversation; the saved session is rewritten on the next turn",
        "  /debug             Toggle debug diagnostics.                State: runtime only",
        "  /exit, /quit       Exit the interactive session.            State: none",
    ]
    .join("\n")
}

/// Handle commands that need no provider, session store, or checkpoint store.
///
/// `/sessions`, `/compact`, and `/rewind` are returned as actions because they
/// need runtime state; their state semantics are stated in [`help_text`].
pub fn execute(
    parsed: &ParsedCommand,
    conversation: &mut Conversation,
    debug_enabled: &mut bool,
) -> CommandOutcome {
    match parsed.command {
        SlashCommand::Help => {
            let mut message = help_text();
            if let Some(topic) = &parsed.argument {
                message.push_str(&format!("\n\n(No per-command help for `{topic}`.)"));
            }
            CommandOutcome::message(CommandAction::Continue, message)
        }
        SlashCommand::Sessions => {
            CommandOutcome::action(CommandAction::Sessions(parsed.argument.clone()))
        }
        SlashCommand::Compact => CommandOutcome::action(CommandAction::Compact),
        SlashCommand::Rewind => {
            CommandOutcome::action(CommandAction::Rewind(parsed.argument.clone()))
        }
        SlashCommand::Clear => {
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
            CommandOutcome::message(
                CommandAction::Continue,
                "Conversation cleared. File changes and shell effects are not reverted.",
            )
        }
        SlashCommand::Debug => {
            *debug_enabled = !*debug_enabled;
            let state = if *debug_enabled {
                "enabled"
            } else {
                "disabled"
            };
            CommandOutcome::message(
                CommandAction::Continue,
                format!("Debug diagnostics {state}."),
            )
        }
        SlashCommand::Exit => CommandOutcome::action(CommandAction::Exit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Message;

    fn conversation() -> Conversation {
        let mut conversation = Conversation::new(None, 5);
        conversation.add_message(Message::system("system instructions"));
        conversation.add_message(Message::user("do the task"));
        conversation.add_message(Message::assistant("working"));
        conversation
    }

    fn parsed(command: SlashCommand) -> ParsedCommand {
        ParsedCommand {
            command,
            argument: None,
        }
    }

    #[test]
    fn help_documents_state_effects_and_rewind_caveat() {
        let help = help_text();
        for command in [
            "/help",
            "/sessions",
            "/compact",
            "/rewind",
            "/clear",
            "/debug",
            "/exit",
            "/quit",
        ] {
            assert!(help.contains(command), "missing {command}");
        }
        assert!(help.contains("conversation only"));
        assert!(help.contains("NOT undone"));
        assert!(help.contains("persisted session"));
    }

    #[test]
    fn clear_keeps_the_system_message_and_resets_iterations() {
        let mut conversation = conversation();
        conversation.next_iteration();
        let outcome = execute(&parsed(SlashCommand::Clear), &mut conversation, &mut false);

        assert_eq!(outcome.action, CommandAction::Continue);
        assert_eq!(conversation.messages.len(), 1);
        assert_eq!(conversation.messages[0].content, "system instructions");
        assert_eq!(conversation.iterations, 0);
        assert!(outcome.message.expect("message").contains("not reverted"));
    }

    #[test]
    fn debug_toggles_runtime_state() {
        let mut conversation = conversation();
        let mut enabled = false;

        let first = execute(
            &parsed(SlashCommand::Debug),
            &mut conversation,
            &mut enabled,
        );
        assert!(enabled);
        assert_eq!(first.action, CommandAction::Continue);

        execute(
            &parsed(SlashCommand::Debug),
            &mut conversation,
            &mut enabled,
        );
        assert!(!enabled);
    }

    #[test]
    fn session_and_rewind_commands_forward_their_argument() {
        let mut conversation = conversation();
        let mut enabled = false;

        let outcome = execute(
            &ParsedCommand {
                command: SlashCommand::Sessions,
                argument: Some("abc".to_string()),
            },
            &mut conversation,
            &mut enabled,
        );
        assert_eq!(
            outcome.action,
            CommandAction::Sessions(Some("abc".to_string()))
        );

        let outcome = execute(
            &ParsedCommand {
                command: SlashCommand::Rewind,
                argument: Some("42".to_string()),
            },
            &mut conversation,
            &mut enabled,
        );
        assert_eq!(
            outcome.action,
            CommandAction::Rewind(Some("42".to_string()))
        );
    }

    #[test]
    fn exit_stops_the_session() {
        let mut conversation = conversation();
        let outcome = execute(&parsed(SlashCommand::Exit), &mut conversation, &mut false);
        assert_eq!(outcome.action, CommandAction::Exit);
    }
}
