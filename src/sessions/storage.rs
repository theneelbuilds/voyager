//! JSON session storage with atomic writes and corruption tolerance.
//!
//! One file per session (`<id>.json`) lives in the user data directory. Saves
//! write a temporary file, copy the previous version to `<id>.json.bak`, then
//! rename the temporary file into place. If the main file is truncated or
//! corrupt, loading falls back to the backup so an interrupted run can still be
//! resumed.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::providers::Message;

/// Environment variable overriding the session directory (used by tests).
pub const ENV_DATA_DIR: &str = "VOYAGER_DATA_DIR";

/// One executed tool call, persisted for recovery and inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolExecution {
    /// Tool name.
    pub tool: String,
    /// Raw JSON arguments.
    pub arguments: String,
    /// Result text returned to the model.
    pub result: String,
    /// Whether the call failed.
    pub is_error: bool,
    /// Unix timestamp in seconds.
    pub timestamp: u64,
}

/// A persisted conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Stable session identifier.
    pub id: String,
    /// Human-readable title derived from the first user prompt.
    #[serde(default)]
    pub title: String,
    /// Working directory the session was created in.
    pub cwd: String,
    /// Provider name.
    pub provider: String,
    /// Model identifier.
    pub model: String,
    /// Creation time, Unix seconds.
    pub created_at: u64,
    /// Last update time, Unix seconds.
    pub updated_at: u64,
    /// Full conversation history.
    #[serde(default)]
    pub messages: Vec<Message>,
    /// Tools executed during the session.
    #[serde(default)]
    pub tool_executions: Vec<ToolExecution>,
}

impl Session {
    /// Number of messages in the session.
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }
}

/// Metadata shown by `--list-sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Session identifier.
    pub id: String,
    /// First user prompt, truncated.
    pub title: String,
    /// Working directory.
    pub cwd: String,
    /// Provider name.
    pub provider: String,
    /// Model identifier.
    pub model: String,
    /// Last update time, Unix seconds.
    pub updated_at: u64,
    /// Number of messages.
    pub message_count: usize,
}

impl From<&Session> for SessionSummary {
    fn from(session: &Session) -> Self {
        Self {
            id: session.id.clone(),
            title: session.title.clone(),
            cwd: session.cwd.clone(),
            provider: session.provider.clone(),
            model: session.model.clone(),
            updated_at: session.updated_at,
            message_count: session.message_count(),
        }
    }
}

/// Directory-backed session store.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    /// Use the configured data directory (`VOYAGER_DATA_DIR` or the platform
    /// data directory).
    pub fn from_env() -> Result<Self> {
        let dir = match std::env::var_os(ENV_DATA_DIR).filter(|value| !value.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => data_dir()
                .context("could not determine a data directory; set VOYAGER_DATA_DIR")?
                .join("voyager")
                .join("sessions"),
        };
        Ok(Self { dir })
    }

    /// Use an explicit directory (tests).
    #[cfg(test)]
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Path of a session's main JSON file.
    pub fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Persist `session` atomically.
    pub fn save(&self, session: &Session) -> Result<()> {
        fs::create_dir_all(&self.dir).with_context(|| {
            format!("failed to create session directory {}", self.dir.display())
        })?;

        let main = self.path_for(&session.id);
        let json = serde_json::to_vec_pretty(session).context("failed to serialize session")?;
        let temp = main.with_extension("json.tmp");

        {
            let mut file = fs::File::create(&temp)
                .with_context(|| format!("failed to create {}", temp.display()))?;
            file.write_all(&json)
                .with_context(|| format!("failed to write {}", temp.display()))?;
            file.sync_all()
                .with_context(|| format!("failed to flush {}", temp.display()))?;
        }

        // Keep the last good version so a truncated main file can be recovered.
        if main.is_file() {
            let backup = main.with_extension("json.bak");
            let _ = fs::copy(&main, &backup);
        }

        fs::rename(&temp, &main)
            .with_context(|| format!("failed to replace {}", main.display()))?;
        Ok(())
    }

    /// Load a session, falling back to the backup file if the main file is
    /// missing or corrupt.
    pub fn load(&self, id: &str) -> Result<Session> {
        let main = self.path_for(id);
        match read_session(&main) {
            Ok(session) => Ok(session),
            Err(error) => {
                let backup = main.with_extension("json.bak");
                match read_session(&backup) {
                    Ok(session) => {
                        tracing::warn!(
                            session = id,
                            "main session file unreadable; recovered from backup"
                        );
                        Ok(session)
                    }
                    Err(_) => Err(error).with_context(|| format!("failed to load session `{id}`")),
                }
            }
        }
    }

    /// List session metadata, newest first. Unreadable sessions are skipped.
    pub fn list(&self) -> Result<Vec<SessionSummary>> {
        if !self.dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut summaries = Vec::new();
        for entry in fs::read_dir(&self.dir)
            .with_context(|| format!("failed to read {}", self.dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }

            let session = read_session(&path).or_else(|error| {
                let backup = path.with_extension("json.bak");
                read_session(&backup).map_err(|_| error)
            });

            match session {
                Ok(session) => summaries.push(SessionSummary::from(&session)),
                Err(error) => {
                    tracing::warn!(
                        path = %path.display(),
                        %error,
                        "skipping unreadable session"
                    );
                }
            }
        }

        summaries.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(summaries)
    }
}

fn read_session(path: &Path) -> Result<Session> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read session file {}", path.display()))?;
    let session: Session = serde_json::from_str(&raw)
        .with_context(|| format!("session file {} is corrupt or truncated", path.display()))?;
    Ok(session)
}

/// Platform user data directory.
fn data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(PathBuf::from)
    } else if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        Some(PathBuf::from(xdg))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
        })
    } else {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn session(id: &str, messages: Vec<Message>) -> Session {
        Session {
            id: id.to_string(),
            title: "Test session".to_string(),
            cwd: "/tmp/project".to_string(),
            provider: "openai".to_string(),
            model: "gpt-test".to_string(),
            created_at: 10,
            updated_at: 20,
            messages,
            tool_executions: vec![ToolExecution {
                tool: "read_file".to_string(),
                arguments: r#"{"path":"a.txt"}"#.to_string(),
                result: "hello".to_string(),
                is_error: false,
                timestamp: 15,
            }],
        }
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = TempDir::new("session-roundtrip");
        let store = SessionStore::with_dir(dir.path());
        let original = session(
            "abc123",
            vec![Message::user("first prompt"), Message::assistant("hello")],
        );

        store.save(&original).expect("save");
        let loaded = store.load("abc123").expect("load");

        assert_eq!(loaded, original);
        assert_eq!(loaded.message_count(), 2);
        assert_eq!(loaded.tool_executions.len(), 1);
    }

    #[test]
    fn saves_atomically_and_leaves_no_temp_file() {
        let dir = TempDir::new("session-atomic");
        let store = SessionStore::with_dir(dir.path());
        let first = session("atomic", vec![Message::user("one")]);
        store.save(&first).expect("first save");

        let mut second = first.clone();
        second.updated_at = 30;
        second.messages.push(Message::assistant("two"));
        store.save(&second).expect("second save");

        let main = store.path_for("atomic");
        let temp = main.with_extension("json.tmp");
        let backup = main.with_extension("json.bak");

        assert!(main.is_file());
        assert!(!temp.exists(), "temporary write file must be renamed");
        assert!(backup.is_file(), "previous version is kept as a backup");
        assert_eq!(
            read_session(&backup).expect("backup parses").messages.len(),
            1
        );
        assert_eq!(read_session(&main).expect("main parses").messages.len(), 2);
    }

    #[test]
    fn truncated_main_file_is_recovered_from_backup() {
        let dir = TempDir::new("session-recover");
        let store = SessionStore::with_dir(dir.path());

        let first = session("recover", vec![Message::user("first")]);
        store.save(&first).expect("first save");

        let mut second = first.clone();
        second.messages.push(Message::assistant("second"));
        second.updated_at = 40;
        store.save(&second).expect("second save");

        // Simulate a partial write that left invalid JSON behind.
        let main = store.path_for("recover");
        fs::write(
            &main,
            "{\"id\":\"recover\",\"messages\":[{\"role\":\"user\"",
        )
        .expect("truncate");

        let recovered = store.load("recover").expect("recover from backup");
        assert_eq!(recovered.messages.len(), 1);
        assert_eq!(recovered.messages[0].content, "first");
    }

    #[test]
    fn corrupt_session_without_backup_is_an_error() {
        let dir = TempDir::new("session-corrupt");
        let store = SessionStore::with_dir(dir.path());
        fs::write(store.path_for("broken"), "not json at all").expect("write");

        let error = store.load("broken").expect_err("must fail");
        let rendered = format!("{error:#}");
        assert!(rendered.contains("broken"), "{rendered}");
    }

    #[test]
    fn list_is_newest_first_and_skips_corrupt_files() {
        let dir = TempDir::new("session-list");
        let store = SessionStore::with_dir(dir.path());

        let mut old = session("old", vec![Message::user("old prompt")]);
        old.updated_at = 10;
        store.save(&old).expect("save old");

        let mut new = session("new", vec![Message::user("new prompt")]);
        new.updated_at = 99;
        store.save(&new).expect("save new");

        fs::write(store.path_for("junk"), "{ broken").expect("write junk");

        let listed = store.list().expect("list");
        let ids: Vec<&str> = listed.iter().map(|summary| summary.id.as_str()).collect();
        assert_eq!(ids, vec!["new", "old"]);
        assert_eq!(listed[0].message_count, 1);
    }

    #[test]
    fn list_of_missing_directory_is_empty() {
        let dir = TempDir::new("session-missing");
        let store = SessionStore::with_dir(dir.path().join("nope"));
        assert!(store.list().expect("list").is_empty());
    }
}
