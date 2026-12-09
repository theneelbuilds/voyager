//! Voyager: a lightweight AI agent harness for the terminal.

mod agent;
mod cli;
mod config;
mod logging;
mod permissions;
mod providers;
mod tools;

#[cfg(test)]
mod test_support;

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

use cli::{Cli, Command};
use config::Settings;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let mut settings = Settings::load()?;
    settings.apply_overrides(cli.provider.as_deref(), cli.model.as_deref());
    if cli.auto_approve {
        settings.auto_approve = true;
    }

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

    // Determine workspace root (current directory)
    let workspace_root = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .to_string_lossy()
        .to_string();

    let agent = agent::Agent::new(settings)?;

    match cli.command {
        Some(Command::Chat) => agent.run_interactive(&workspace_root).await,
        None => match cli.prompt.as_deref() {
            // `run_once` streams the response through the terminal UI.
            Some(prompt) => {
                agent.run_once(&workspace_root, prompt).await?;
                Ok(())
            }
            None => agent.run_interactive(&workspace_root).await,
        },
    }
}
