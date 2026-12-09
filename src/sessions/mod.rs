//! Session persistence, autosave and resume support.

pub mod checkpoint;
pub mod storage;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

use crate::providers::{Message, Role};

pub use checkpoint::{Checkpoint, CheckpointStore};
pub use storage::{Session, SessionStore, SessionSummary, ToolExecution};

/// Current Unix time in seconds.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

/// Generate a sortable-enough unique session identifier.
pub fn generate_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}{counter:04x}")
}

/// Derive a session title from the first user message.
pub fn derive_title(messages: &[Message]) -> String {
    messages
        .iter()
        .find(|message| message.role == Role::User)
        .map(|message| {
            let single_line = message
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let mut title: String = single_line.chars().take(80).collect();
            if single_line.chars().count() > 80 {
                title.push('…');
            }
            title
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "Untitled session".to_string())
}

/// Owns the session being written and autosaves it after each turn.
#[derive(Debug)]
pub struct SessionRecorder {
    store: SessionStore,
    session: Session,
}

impl SessionRecorder {
    /// Start a new session and persist its metadata immediately.
    pub fn create(
        store: SessionStore,
        cwd: String,
        provider: String,
        model: String,
    ) -> Result<Self> {
        let now = now_secs();
        let session = Session {
            id: generate_id(),
            title: String::new(),
            cwd,
            provider,
            model,
            created_at: now,
            updated_at: now,
            messages: Vec::new(),
            tool_executions: Vec::new(),
        };
        store.save(&session)?;
        Ok(Self { store, session })
    }

    /// Resume a stored session.
    pub fn resume(store: SessionStore, id: &str) -> Result<Self> {
        let session = store.load(id)?;
        Ok(Self { store, session })
    }

    /// Session identifier.
    pub fn id(&self) -> &str {
        &self.session.id
    }

    /// A snapshot of the stored messages.
    pub fn messages(&self) -> Vec<Message> {
        self.session.messages.clone()
    }

    /// Persist the current conversation and optionally append a tool execution.
    ///
    /// Called after each turn and each tool result so an interrupted run can be
    /// resumed from the last completed step.
    pub fn snapshot(&mut self, messages: &[Message], tool: Option<ToolExecution>) -> Result<()> {
        self.session.messages = messages.to_vec();
        if let Some(tool) = tool {
            self.session.tool_executions.push(tool);
        }
        if self.session.title.is_empty() {
            self.session.title = derive_title(messages);
        }
        self.session.updated_at = now_secs();
        self.store.save(&self.session)
    }
}

/// Render a session list as a simple aligned table.
pub fn render_session_list(sessions: &[SessionSummary]) -> String {
    if sessions.is_empty() {
        return "No saved sessions.".to_string();
    }

    let mut out = format!(
        "{:<20}  {:<16}  {:>4}  {:<12}  TITLE\n",
        "ID", "UPDATED (UTC)", "MSGS", "MODEL"
    );
    for session in sessions {
        out.push_str(&format!(
            "{:<20}  {:<16}  {:>4}  {:<12}  {}\n",
            session.id,
            format_time(session.updated_at),
            session.message_count,
            session.model,
            session.title
        ));
    }
    out
}

/// Format Unix seconds as `YYYY-MM-DD HH:MM` in UTC.
pub fn format_time(seconds: u64) -> String {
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
    use crate::test_support::TempDir;

    #[test]
    fn recorder_autosaves_turns_and_tool_runs() {
        let dir = TempDir::new("recorder");
        let store = SessionStore::with_dir(dir.path());
        let mut recorder = SessionRecorder::create(
            store.clone(),
            "/tmp/project".to_string(),
            "openai".to_string(),
            "gpt-test".to_string(),
        )
        .expect("create session");
        let id = recorder.id().to_string();

        recorder
            .snapshot(&[Message::user("Fix the build")], None)
            .expect("snapshot turn");

        let execution = ToolExecution {
            tool: "run_command".to_string(),
            arguments: r#"{"command":"cargo","args":["build"]}"#.to_string(),
            result: "finished".to_string(),
            is_error: false,
            timestamp: now_secs(),
        };
        recorder
            .snapshot(
                &[
                    Message::user("Fix the build"),
                    Message::assistant("running the build"),
                ],
                Some(execution),
            )
            .expect("snapshot tool");

        let loaded = store.load(&id).expect("load");
        assert_eq!(loaded.title, "Fix the build");
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.tool_executions.len(), 1);
    }

    #[test]
    fn title_is_truncated_from_first_user_message() {
        let title = derive_title(&[Message::user(format!("word {}", "x".repeat(200)))]);
        assert!(title.chars().count() <= 81);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn generated_ids_are_unique() {
        let first = generate_id();
        let second = generate_id();
        assert_ne!(first, second);
    }

    #[test]
    fn formats_unix_time_as_utc() {
        assert_eq!(format_time(0), "1970-01-01 00:00");
        assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13");
    }

    #[test]
    fn renders_an_aligned_session_table() {
        let empty = render_session_list(&[]);
        assert_eq!(empty, "No saved sessions.");

        let table = render_session_list(&[SessionSummary {
            id: "abc".to_string(),
            title: "Fix the build".to_string(),
            cwd: "/tmp".to_string(),
            provider: "openai".to_string(),
            model: "gpt-test".to_string(),
            updated_at: 0,
            message_count: 3,
        }]);
        assert!(table.contains("ID"));
        assert!(table.contains("abc"));
        assert!(table.contains("1970-01-01 00:00"));
        assert!(table.contains("Fix the build"));
    }
}
