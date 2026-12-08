//! Voyager: a lightweight AI agent harness for the terminal.

mod cli;
mod config;
mod logging;
mod providers;

use anyhow::Result;
use clap::Parser;
use tokio::io::AsyncWriteExt;

use cli::{Cli, Command};
use config::Settings;
use providers::{ChatRequest, Message, StreamEvent};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let mut settings = Settings::load()?;
    settings.apply_overrides(cli.provider.as_deref(), cli.model.as_deref());

    logging::init(cli.debug, settings.api_key.as_deref());

    tracing::debug!(
        provider = %settings.provider,
        model = %settings.model,
        base_url = %settings.base_url,
        timeout_secs = settings.timeout,
        max_iterations = settings.max_iterations,
        "resolved settings"
    );

    if cli.list_sessions {
        println!("Session listing is not implemented yet (Phase 5).");
        return Ok(());
    }

    if let Some(session_id) = cli.resume.as_deref() {
        println!("Resuming session {session_id} is not implemented yet (Phase 5).");
        return Ok(());
    }

    match cli.command {
        Some(Command::Chat) => run_interactive(&settings),
        None => match cli.prompt.as_deref() {
            Some(prompt) => run_once(&settings, prompt).await,
            None => run_interactive(&settings),
        },
    }
}

/// Stream a single prompt to the configured provider and print the answer.
///
/// This is the smallest end-to-end use of the provider layer; the agent loop
/// and tool execution arrive in Phase 2 and Phase 3.
async fn run_once(settings: &Settings, prompt: &str) -> Result<()> {
    let provider = providers::build(settings)?;
    let request = ChatRequest::new(vec![Message::user(prompt)]);
    let mut events = provider.chat_stream(request).await?;

    let mut stdout = tokio::io::stdout();
    while let Some(event) = events.recv().await {
        match event? {
            StreamEvent::TextDelta(text) => {
                stdout.write_all(text.as_bytes()).await?;
                stdout.flush().await?;
            }
            StreamEvent::ToolCallDelta { index, name, .. } => {
                tracing::debug!(
                    index,
                    name = name.as_deref().unwrap_or(""),
                    "ignoring tool call; tools arrive in Phase 3"
                );
            }
            StreamEvent::Done => break,
            StreamEvent::Error { message } => anyhow::bail!("provider stream error: {message}"),
        }
    }

    stdout.write_all(b"\n").await?;
    stdout.flush().await?;
    Ok(())
}

fn run_interactive(settings: &Settings) -> Result<()> {
    println!(
        "voyager {} — provider: {}, model: {}",
        env!("CARGO_PKG_VERSION"),
        settings.provider,
        settings.model
    );
    println!("The interactive agent loop is not implemented yet (Phase 2).");
    println!("Send a one-shot prompt instead: voyager \"your prompt\"");
    Ok(())
}
