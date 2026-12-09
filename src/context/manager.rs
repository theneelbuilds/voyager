//! Request context assembly.
//!
//! The manager owns the static parts of a request (base instructions and the
//! discovered `AGENTS.md` files) and the session's file-tracking state. The
//! system message is rebuilt in place before every request, so instructions are
//! never injected twice even after compaction or a resumed session. Budget
//! handling is delegated to [`super::compaction`].

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::compaction::{
    self, DEFAULT_KEEP_RECENT_MESSAGES, DEFAULT_KEEP_RECENT_TOOL_RESULTS, estimate_messages_tokens,
};
use crate::permissions::Workspace;
use crate::providers::{Message, Provider, Role, ToolCall};

/// An `AGENTS.md` file discovered for the current project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentsFile {
    /// Path the file was read from.
    pub path: PathBuf,
    /// Trimmed file contents.
    pub content: String,
}

/// Discover `AGENTS.md` files from the user level and the project hierarchy.
///
/// Order is deterministic and goes from least to most specific: the optional
/// user-level file first, then the project root, then each directory down to
/// `cwd`. Duplicate paths (for example through symlinks) and duplicate contents
/// are injected only once.
pub fn discover_agents_md(project_root: &Path, cwd: &Path) -> Vec<AgentsFile> {
    let user = user_agents_md_path();
    discover_agents_md_with_user(project_root, cwd, user.as_deref())
}

/// Like [`discover_agents_md`], but with an explicit user-level file.
pub fn discover_agents_md_with_user(
    project_root: &Path,
    cwd: &Path,
    user: Option<&Path>,
) -> Vec<AgentsFile> {
    let mut candidates = Vec::new();
    if let Some(user) = user {
        candidates.push(user.to_path_buf());
    }

    let root = project_root
        .canonicalize()
        .unwrap_or_else(|_| project_root.to_path_buf());
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());

    let mut ancestors = Vec::new();
    let mut current = Some(cwd.as_path());
    while let Some(dir) = current {
        ancestors.push(dir.to_path_buf());
        if dir == root {
            break;
        }
        current = dir.parent();
    }
    ancestors.reverse();

    for dir in ancestors {
        candidates.push(dir.join("AGENTS.md"));
    }

    let mut seen_paths = BTreeSet::new();
    let mut seen_content = BTreeSet::new();
    let mut files = Vec::new();

    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        let canonical = candidate
            .canonicalize()
            .unwrap_or_else(|_| candidate.clone());
        if !seen_paths.insert(canonical) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&candidate) else {
            continue;
        };
        let content = content.trim().to_string();
        if content.is_empty() || !seen_content.insert(content.clone()) {
            continue;
        }
        files.push(AgentsFile {
            path: candidate,
            content,
        });
    }

    files
}

/// User-level instructions path (`$XDG_CONFIG_HOME/voyager/AGENTS.md`).
fn user_agents_md_path() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty())
    {
        Some(PathBuf::from(xdg))
    } else {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
    };
    base.map(|dir| dir.join("voyager").join("AGENTS.md"))
}

/// Nearest project root at or above `cwd`, falling back to the workspace root.
///
/// A directory is a project root when it contains a common project marker such
/// as `.git`, `Cargo.toml`, `package.json`, `pyproject.toml`, or `go.mod`.
fn project_root(workspace_root: &Path, cwd: &Path) -> PathBuf {
    let start = if cwd.starts_with(workspace_root) {
        cwd
    } else {
        workspace_root
    };

    let mut current = Some(start);
    while let Some(dir) = current {
        if is_project_root(dir) {
            return dir.to_path_buf();
        }
        current = dir.parent();
    }
    workspace_root.to_path_buf()
}

fn is_project_root(dir: &Path) -> bool {
    [
        ".git",
        ".hg",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
    ]
    .iter()
    .any(|marker| dir.join(marker).exists())
}

fn render_project_instructions(files: &[AgentsFile]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut rendered = String::from("# Project instructions (AGENTS.md)\n");
    for file in files {
        rendered.push_str("\n## ");
        rendered.push_str(&file.path.display().to_string());
        rendered.push('\n');
        rendered.push_str(&file.content);
        rendered.push('\n');
    }
    rendered
}

/// Files read, modified, or created during a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileTracker {
    read: BTreeSet<String>,
    modified: BTreeSet<String>,
    created: BTreeSet<String>,
}

impl FileTracker {
    /// Record the file effect of a tool call *before* it executes.
    ///
    /// Calling this before `write_file` runs lets the tracker distinguish a new
    /// file from an overwrite. Failures (unknown tool, bad arguments, paths
    /// outside the workspace) are ignored: tracking never blocks execution.
    pub fn record_call(&mut self, call: &ToolCall, workspace: &Workspace) {
        let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
            return;
        };
        let Some(requested) = args.get("path").and_then(|value| value.as_str()) else {
            return;
        };
        let Ok(resolved) = workspace.resolve(requested) else {
            return;
        };
        let display = workspace.display(&resolved);

        match call.name.as_str() {
            "read_file" if resolved.exists() => {
                self.read.insert(display);
            }
            "write_file" => {
                if resolved.exists() {
                    self.modified.insert(display.clone());
                    self.created.remove(&display);
                } else {
                    self.created.insert(display);
                }
            }
            "edit_file" if resolved.exists() => {
                self.modified.insert(display);
            }
            _ => {}
        }
    }

    /// Files read this session.
    #[cfg(test)]
    pub fn read(&self) -> &BTreeSet<String> {
        &self.read
    }

    /// Files modified this session.
    #[cfg(test)]
    pub fn modified(&self) -> &BTreeSet<String> {
        &self.modified
    }

    /// Files created this session.
    #[cfg(test)]
    pub fn created(&self) -> &BTreeSet<String> {
        &self.created
    }

    /// Whether anything has been touched yet.
    pub fn is_empty(&self) -> bool {
        self.read.is_empty() && self.modified.is_empty() && self.created.is_empty()
    }

    /// Short reminder included in the system message when context is rebuilt.
    pub fn reminder(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut reminder = String::from("# Files touched this session\n");
        push_list(&mut reminder, "Read", &self.read);
        push_list(&mut reminder, "Modified", &self.modified);
        push_list(&mut reminder, "Created", &self.created);
        reminder
    }
}

fn push_list(out: &mut String, label: &str, files: &BTreeSet<String>) {
    if files.is_empty() {
        return;
    }
    out.push_str("- ");
    out.push_str(label);
    out.push_str(": ");
    out.push_str(&files.iter().cloned().collect::<Vec<_>>().join(", "));
    out.push('\n');
}

/// Assembles the request context and keeps it inside the token budget.
#[derive(Debug, Clone)]
pub struct ContextManager {
    base_system_prompt: String,
    project_instructions: String,
    files: FileTracker,
    max_context_tokens: usize,
    keep_recent_messages: usize,
}

impl ContextManager {
    /// Discover project instructions and build a manager for a workspace.
    ///
    /// Instructions are read from the project root (the nearest Git root above
    /// the workspace, or the workspace itself) down to `cwd`. Tool access stays
    /// confined to the workspace; only instructions may come from its parents.
    pub fn new(
        workspace_root: &Path,
        cwd: &Path,
        base_system_prompt: impl Into<String>,
        max_context_tokens: usize,
    ) -> Self {
        let root = project_root(workspace_root, cwd);
        let files = discover_agents_md(&root, cwd);
        Self::with_files(base_system_prompt, files, max_context_tokens)
    }

    /// Build a manager from already-discovered instruction files.
    pub fn with_files(
        base_system_prompt: impl Into<String>,
        files: Vec<AgentsFile>,
        max_context_tokens: usize,
    ) -> Self {
        Self {
            base_system_prompt: base_system_prompt.into(),
            project_instructions: render_project_instructions(&files),
            files: FileTracker::default(),
            max_context_tokens,
            keep_recent_messages: DEFAULT_KEEP_RECENT_MESSAGES,
        }
    }

    /// The assembled system message (base + instructions + file reminder).
    pub fn system_message(&self) -> Message {
        Message::system(self.system_content())
    }

    /// The assembled system message as text.
    pub fn system_content(&self) -> String {
        let mut content = self.base_system_prompt.trim_end().to_string();
        if !self.project_instructions.is_empty() {
            content.push_str("\n\n");
            content.push_str(&self.project_instructions);
        }
        let reminder = self.files.reminder();
        if !reminder.is_empty() {
            content.push_str("\n\n");
            content.push_str(&reminder);
        }
        content
    }

    /// Replace the leading system message in place (or insert one).
    ///
    /// This is the only place instructions are injected, so repeated calls
    /// cannot duplicate `AGENTS.md`.
    pub fn refresh_system_message(&self, messages: &mut Vec<Message>) {
        let desired = self.system_message();
        match messages.first_mut() {
            Some(first) if first.role == Role::System => *first = desired,
            _ => messages.insert(0, desired),
        }
    }

    /// Record the file effect of a tool call before it executes.
    pub fn before_tool(&mut self, call: &ToolCall, workspace: &Workspace) {
        self.files.record_call(call, workspace);
    }

    /// Files touched during this session.
    #[cfg(test)]
    pub fn files(&self) -> &FileTracker {
        &self.files
    }

    /// Refresh instructions and shrink `messages` until it fits the budget.
    ///
    /// Stage one trims obsolete tool output. Stage two summarizes older turns;
    /// the summary preserves goals, constraints, decisions, and file/tool state.
    pub async fn prepare_messages(
        &mut self,
        provider: &dyn Provider,
        messages: &mut Vec<Message>,
    ) -> Result<()> {
        self.refresh_system_message(messages);

        let mut estimate = estimate_messages_tokens(messages);
        if estimate > self.max_context_tokens {
            let outcome = compaction::trim_tool_outputs(
                messages,
                self.max_context_tokens,
                DEFAULT_KEEP_RECENT_TOOL_RESULTS,
            );
            estimate = outcome.tokens;
            if outcome.changed {
                tracing::debug!(
                    tokens = estimate,
                    budget = self.max_context_tokens,
                    "trimmed obsolete tool output"
                );
            }
        }

        if estimate > self.max_context_tokens {
            let before = messages.len();
            let compacted = compaction::compact(
                provider,
                std::mem::take(messages),
                self.max_context_tokens,
                self.keep_recent_messages,
            )
            .await?;
            *messages = compacted;
            tracing::debug!(
                before,
                after = messages.len(),
                "compacted conversation context"
            );
        }

        Ok(())
    }

    /// Compact on request, even when the conversation is inside the budget.
    pub async fn compact_now(
        &mut self,
        provider: &dyn Provider,
        messages: &mut Vec<Message>,
    ) -> Result<()> {
        self.refresh_system_message(messages);
        let compacted = compaction::compact_forced(
            provider,
            std::mem::take(messages),
            self.max_context_tokens,
            self.keep_recent_messages,
        )
        .await?;
        *messages = compacted;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::mock::MockProvider;

    fn agents(path: &Path, content: &str) -> AgentsFile {
        AgentsFile {
            path: path.to_path_buf(),
            content: content.to_string(),
        }
    }

    #[test]
    fn discovery_is_root_to_cwd_and_deduplicates() {
        let dir = crate::test_support::TempDir::new("agents-discovery");
        let root = dir.path();
        let nested = root.join("crates").join("app");
        std::fs::create_dir_all(&nested).expect("create nested dirs");

        std::fs::write(root.join("AGENTS.md"), "root rules\n").expect("write root");
        std::fs::write(root.join("crates").join("AGENTS.md"), "crates rules\n")
            .expect("write middle");
        std::fs::write(nested.join("AGENTS.md"), "app rules\n").expect("write nested");

        let user = root.join("user-AGENTS.md");
        std::fs::write(&user, "user rules\n").expect("write user");

        let files = discover_agents_md_with_user(root, &nested, Some(&user));
        let contents: Vec<&str> = files.iter().map(|file| file.content.as_str()).collect();
        assert_eq!(
            contents,
            vec!["user rules", "root rules", "crates rules", "app rules"]
        );

        // A symlink to an already-seen file is ignored, not injected twice.
        let duplicate = nested.join("DUPLICATE.md");
        std::fs::write(&duplicate, "app rules\n").expect("write duplicate");
        let with_duplicate = discover_agents_md_with_user(root, &nested, Some(&duplicate));
        assert_eq!(with_duplicate.len(), 3);
    }

    #[test]
    fn discovery_skips_empty_files() {
        let dir = crate::test_support::TempDir::new("agents-empty");
        std::fs::write(dir.path().join("AGENTS.md"), "   \n").expect("write empty");
        let files = discover_agents_md_with_user(dir.path(), dir.path(), None);
        assert!(files.is_empty());
    }

    #[test]
    fn project_root_prefers_the_nearest_git_root() {
        let dir = crate::test_support::TempDir::new("project-root");
        let nested = dir.path().join("a").join("b");
        std::fs::create_dir_all(&nested).expect("create nested");
        std::fs::create_dir_all(dir.path().join(".git")).expect("create git dir");

        assert_eq!(project_root(&nested, &nested), *dir.path());
    }

    #[test]
    fn project_root_falls_back_to_the_workspace() {
        let dir = crate::test_support::TempDir::new("project-root-fallback");
        let nested = dir.path().join("a");
        std::fs::create_dir_all(&nested).expect("create nested");

        assert_eq!(project_root(&nested, &nested), nested);
    }

    #[test]
    fn system_message_contains_instructions_once() {
        let files = vec![
            agents(Path::new("/project/AGENTS.md"), "be careful"),
            agents(Path::new("/project/sub/AGENTS.md"), "run tests"),
        ];
        let manager = ContextManager::with_files("base prompt", files, 10_000);

        let mut messages = vec![Message::user("hello")];
        manager.refresh_system_message(&mut messages);
        manager.refresh_system_message(&mut messages);

        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, Role::System);
        assert_eq!(messages[0].content.matches("be careful").count(), 1);
        assert_eq!(messages[0].content.matches("run tests").count(), 1);
        assert_eq!(messages[0].content.matches("base prompt").count(), 1);
    }

    #[test]
    fn file_tracking_distinguishes_created_from_modified() {
        let dir = crate::test_support::TempDir::new("file-tracking");
        dir.write("existing.txt", "old");
        let workspace = Workspace::new(dir.path()).expect("workspace");
        let mut manager = ContextManager::with_files("base", Vec::new(), 10_000);

        manager.before_tool(
            &ToolCall {
                id: "1".to_string(),
                name: "write_file".to_string(),
                arguments: r#"{"path":"existing.txt","content":"new"}"#.to_string(),
            },
            &workspace,
        );
        manager.before_tool(
            &ToolCall {
                id: "2".to_string(),
                name: "write_file".to_string(),
                arguments: r#"{"path":"fresh.txt","content":"new"}"#.to_string(),
            },
            &workspace,
        );
        manager.before_tool(
            &ToolCall {
                id: "3".to_string(),
                name: "read_file".to_string(),
                arguments: r#"{"path":"existing.txt"}"#.to_string(),
            },
            &workspace,
        );

        assert!(manager.files().modified().contains("existing.txt"));
        assert!(manager.files().created().contains("fresh.txt"));
        assert!(manager.files().read().contains("existing.txt"));

        let system = manager.system_message();
        assert!(system.content.contains("Modified: existing.txt"));
        assert!(system.content.contains("Created: fresh.txt"));
        assert!(system.content.contains("Read: existing.txt"));
    }

    #[tokio::test]
    async fn over_budget_context_is_compacted() {
        let provider = MockProvider::text("Summary: goal is the original task");
        let mut manager = ContextManager::with_files("base", Vec::new(), 200);
        let mut messages = vec![Message::system("base"), Message::user("original task")];
        for index in 0..10 {
            messages.push(Message::user(format!(
                "message {index} {}",
                "q".repeat(400)
            )));
        }
        messages.push(Message::assistant("latest"));

        manager
            .prepare_messages(&provider, &mut messages)
            .await
            .expect("prepare succeeds");

        assert!(messages.len() < 12);
        assert!(
            messages
                .iter()
                .any(|message| message.content.contains("Summary"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.content.contains("original task"))
        );
        assert_eq!(messages.last().map(|m| m.content.as_str()), Some("latest"));
    }
}
