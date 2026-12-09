//! Command-line interface for the `voyager` binary.
//!
//! The CLI only parses arguments; all behaviour lives elsewhere so that the
//! agent runtime stays independent of the terminal interface.

use clap::{Parser, Subcommand};

/// Fast, tiny, free and open-source AI coding agent for your terminal.
#[derive(Debug, Parser)]
#[command(name = "voyager", version, about)]
pub struct Cli {
    /// One-shot prompt. Omit it to start an interactive session.
    #[arg(value_name = "PROMPT")]
    pub prompt: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,

    /// Model to use, overriding configuration.
    #[arg(long, global = true, value_name = "MODEL")]
    pub model: Option<String>,

    /// Provider to use, overriding configuration.
    #[arg(long, global = true, value_name = "PROVIDER")]
    pub provider: Option<String>,

    /// Resume a saved session (parsed only; sessions arrive in Phase 5).
    #[arg(long, value_name = "SESSION_ID")]
    pub resume: Option<String>,

    /// List saved sessions (parsed only; sessions arrive in Phase 5).
    #[arg(long)]
    pub list_sessions: bool,

    /// Approve every tool whose permission policy is `ask` without prompting.
    #[arg(long)]
    pub auto_approve: bool,

    /// Enable debug logging. `RUST_LOG` also opts in and takes precedence.
    #[arg(long)]
    pub debug: bool,
}

/// Subcommands accepted by `voyager`.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start an interactive conversation.
    Chat,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_shot_prompt() {
        let cli = Cli::try_parse_from(["voyager", "explain this repo"]).expect("should parse");
        assert_eq!(cli.prompt.as_deref(), Some("explain this repo"));
        assert!(cli.command.is_none());
    }

    #[test]
    fn parses_chat_subcommand() {
        let cli = Cli::try_parse_from(["voyager", "chat"]).expect("should parse");
        assert!(cli.prompt.is_none());
        assert!(matches!(cli.command, Some(Command::Chat)));
    }

    #[test]
    fn parses_global_overrides() {
        let cli = Cli::try_parse_from([
            "voyager",
            "--provider",
            "openai",
            "--model",
            "gpt-4o-mini",
            "hello",
        ])
        .expect("should parse");
        assert_eq!(cli.provider.as_deref(), Some("openai"));
        assert_eq!(cli.model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(cli.prompt.as_deref(), Some("hello"));
    }

    #[test]
    fn parses_overrides_after_subcommand() {
        let cli = Cli::try_parse_from(["voyager", "chat", "--model", "m"]).expect("should parse");
        assert_eq!(cli.model.as_deref(), Some("m"));
        assert!(matches!(cli.command, Some(Command::Chat)));
    }

    #[test]
    fn parses_resume_and_list_sessions() {
        let cli = Cli::try_parse_from(["voyager", "--resume", "abc123"]).expect("should parse");
        assert_eq!(cli.resume.as_deref(), Some("abc123"));

        let cli = Cli::try_parse_from(["voyager", "--list-sessions"]).expect("should parse");
        assert!(cli.list_sessions);
    }

    #[test]
    fn parses_debug_flag() {
        let cli = Cli::try_parse_from(["voyager", "--debug"]).expect("should parse");
        assert!(cli.debug);
        assert!(
            !Cli::try_parse_from(["voyager"])
                .expect("should parse")
                .debug
        );
    }

    #[test]
    fn parses_auto_approve_flag() {
        let cli = Cli::try_parse_from(["voyager", "--auto-approve"]).expect("should parse");
        assert!(cli.auto_approve);
        assert!(
            !Cli::try_parse_from(["voyager"])
                .expect("should parse")
                .auto_approve
        );
    }

    #[test]
    fn exposes_version_and_help() {
        let error = Cli::try_parse_from(["voyager", "--version"]).expect_err("version exits");
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);

        let error = Cli::try_parse_from(["voyager", "--help"]).expect_err("help exits");
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
    }

    #[test]
    fn rejects_unknown_flags() {
        let error = Cli::try_parse_from(["voyager", "--nope"]).expect_err("should fail");
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }
}
