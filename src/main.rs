//! Voyager: a lightweight AI agent harness for the terminal.

mod agent;
mod cli;
mod config;
mod context;
mod logging;
mod permissions;
mod providers;
mod sessions;
mod tools;

#[cfg(test)]
mod test_support;

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;

use cli::{Cli, Command};
use config::Settings;
use sessions::{SessionStore, SessionSummary};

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
        print_sessions(&store.list()?);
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

/// Print the session list as a simple aligned table.
fn print_sessions(sessions: &[SessionSummary]) {
    if sessions.is_empty() {
        println!("No saved sessions.");
        return;
    }

    println!(
        "{:<20}  {:<16}  {:>4}  {:<12}  TITLE",
        "ID", "UPDATED (UTC)", "MSGS", "MODEL"
    );
    for session in sessions {
        println!(
            "{:<20}  {:<16}  {:>4}  {:<12}  {}",
            session.id,
            format_time(session.updated_at),
            session.message_count,
            session.model,
            session.title
        );
    }
}

/// Format Unix seconds as `YYYY-MM-DD HH:MM` in UTC.
fn format_time(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let seconds_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

/// Convert days since 1970-01-01 to a civil (year, month, day) date.
fn civil_from_days(days: i64) -> (i64, u64, u64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_time_as_utc() {
        assert_eq!(format_time(0), "1970-01-01 00:00");
        assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13");
    }

    #[test]
    fn prints_a_message_for_an_empty_session_list() {
        // Exercise the branch without asserting on stdout.
        print_sessions(&[]);
    }
}
