//! Session persistence, autosave and resume support.

pub mod storage;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

use crate::providers::{Message, Role};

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
}
