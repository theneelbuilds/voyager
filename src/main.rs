//! Voyager: a lightweight AI agent harness for the terminal.

mod agent;
mod cli;
mod commands;
mod config;
mod context;
mod hooks;
mod logging;
mod permissions;
mod providers;
mod sessions;
mod skills;
mod subagents;
mod tools;

#[cfg(test)]
mod test_support;

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

use cli::{Cli, Command};
use config::Settings;
use sessions::SessionStore;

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
        max_context_tokens = settings.max_context_tokens,
        "resolved settings"
    );

    if cli.list_sessions {
        let store = SessionStore::from_env()?;
        print!("{}", sessions::render_session_list(&store.list()?));
        return Ok(());
    }

    // Determine workspace root (current directory)
    let workspace_root = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .to_string_lossy()
        .to_string();

    let agent = agent::Agent::new(settings)?;

    if let Some(session_id) = cli.resume.as_deref() {
        return agent
            .resume(&workspace_root, session_id, cli.prompt.as_deref())
            .await;
    }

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
