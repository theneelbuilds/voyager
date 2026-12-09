//! Permission and workspace-boundary enforcement.
//!
//! Every tool execution goes through [`Permissions::authorize`] and every
//! filesystem access goes through [`Workspace::resolve`], so neither policy nor
//! path boundaries can be bypassed by a tool.

pub mod policy;
pub mod sandbox;

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

pub use policy::{Confirmer, Decision, Policy, TerminalConfirmer};

use policy::preview_arguments;

/// A permission or boundary violation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PermissionError {
    /// The policy or the user refused the call.
    #[error("permission denied for `{tool}`: {reason}")]
    Denied {
        /// Tool that was refused.
        tool: String,
        /// Why it was refused.
        reason: String,
    },
    /// The requested path resolves outside the workspace.
    #[error("path `{path}` is outside the workspace {root}")]
    OutsideWorkspace {
        /// Path as requested by the model.
        path: String,
        /// Workspace root the boundary is anchored at.
        root: String,
    },
    /// The path cannot be used at all.
    #[error("invalid path: {0}")]
    InvalidPath(String),
    /// The path could not be resolved, for example a dangling symlink.
    #[error("cannot resolve path: {0}")]
    Resolve(String),
}

/// Canonical workspace root; all filesystem tools are confined to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    /// Canonicalize `root` and use it as the workspace boundary.
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            root: root.as_ref().canonicalize()?,
        })
    }

    /// Canonical workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a model-supplied path, rejecting escapes from the workspace.
    ///
    /// Handles `..` traversal, absolute paths, and symlinks: the deepest
    /// existing ancestor is canonicalized and must still be inside the
    /// workspace, so a symlink pointing elsewhere is refused.
    pub fn resolve(&self, requested: &str) -> Result<PathBuf, PermissionError> {
        let requested = requested.trim();
        if requested.is_empty() {
            return Err(PermissionError::InvalidPath("path is empty".to_string()));
        }

        let raw = Path::new(requested);
        let candidate = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.root.join(raw)
        };
        let normalized = normalize(&candidate);

        if !normalized.starts_with(&self.root) {
            return Err(self.outside(requested));
        }

        // Canonicalize the deepest existing part to catch symlink escapes.
        let existing = deepest_existing(&normalized);
        let resolved = existing.canonicalize().map_err(|error| {
            PermissionError::Resolve(format!("{}: {error}", existing.display()))
        })?;
        if !resolved.starts_with(&self.root) {
            return Err(self.outside(requested));
        }

        Ok(normalized)
    }

    /// Render `path` relative to the workspace for tool output.
    pub fn display(&self, path: &Path) -> String {
        match path.strip_prefix(&self.root) {
            Ok(relative) if relative.as_os_str().is_empty() => ".".to_string(),
            Ok(relative) => relative.display().to_string(),
            Err(_) => path.display().to_string(),
        }
    }

    fn outside(&self, requested: &str) -> PermissionError {
        PermissionError::OutsideWorkspace {
            path: requested.to_string(),
            root: self.root.display().to_string(),
        }
    }
}

/// Resolved permission gate used by every tool call.
pub struct Permissions {
    policy: Policy,
    confirmer: Arc<dyn Confirmer>,
}

impl Permissions {
    /// Combine a policy with the way `Ask` decisions are answered.
    pub fn new(policy: Policy, confirmer: Arc<dyn Confirmer>) -> Self {
        Self { policy, confirmer }
    }

    /// Decide whether `tool` may run with `args`.
    ///
    /// Returns the granting [`Decision`] so callers can log how it was allowed.
    pub async fn authorize(&self, tool: &str, args: &Value) -> Result<Decision, PermissionError> {
        match self.policy.decision(tool) {
            Decision::Allow => Ok(Decision::Allow),
            Decision::Deny => Err(PermissionError::Denied {
                tool: tool.to_string(),
                reason: "the permission policy denies this tool".to_string(),
            }),
            Decision::Ask => {
                if self.policy.auto_approve() {
                    tracing::debug!(tool, "auto-approved by policy");
                    return Ok(Decision::Allow);
                }
                let preview = preview_arguments(args);
                if self.confirmer.confirm(tool, &preview).await {
                    Ok(Decision::Ask)
                } else {
                    Err(PermissionError::Denied {
                        tool: tool.to_string(),
                        reason: "the user did not approve the call".to_string(),
                    })
                }
            }
        }
    }
}

/// Lexically normalize `.` and `..` without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Path::new(std::path::MAIN_SEPARATOR_STR)),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

/// Deepest ancestor of `path` that exists on disk (following no symlinks yet).
fn deepest_existing(path: &Path) -> &Path {
    let mut current = path;
    loop {
        if current.symlink_metadata().is_ok() {
            return current;
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => return current,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::policy::ConfirmFuture;
    use super::*;
    use crate::test_support::TempDir;

    struct FixedConfirmer(bool);

    impl Confirmer for FixedConfirmer {
        fn confirm<'a>(&'a self, _tool: &'a str, _preview: &'a str) -> ConfirmFuture<'a> {
            let answer = self.0;
            Box::pin(async move { answer })
        }
    }

    #[tokio::test]
    async fn allow_decision_runs_without_asking() {
        let permissions = Permissions::new(Policy::conservative(), Arc::new(FixedConfirmer(false)));
        let decision = permissions
            .authorize("read_file", &serde_json::json!({"path": "a.txt"}))
            .await
            .expect("allowed");
        assert_eq!(decision, Decision::Allow);
    }

    #[tokio::test]
    async fn deny_decision_never_asks() {
        let permissions = Permissions::new(Policy::conservative(), Arc::new(FixedConfirmer(true)));
        let error = permissions
            .authorize("delete_everything", &serde_json::json!({}))
            .await
            .expect_err("denied");
        assert!(matches!(error, PermissionError::Denied { .. }));
        assert!(error.to_string().contains("delete_everything"));
    }

    #[tokio::test]
    async fn ask_uses_the_confirmer() {
        let permissions = Permissions::new(Policy::conservative(), Arc::new(FixedConfirmer(true)));
        assert_eq!(
            permissions
                .authorize("write_file", &serde_json::json!({"path": "a"}))
                .await
                .expect("approved"),
            Decision::Ask
        );

        let permissions = Permissions::new(Policy::conservative(), Arc::new(FixedConfirmer(false)));
        let error = permissions
            .authorize("write_file", &serde_json::json!({"path": "a"}))
            .await
            .expect_err("declined");
        assert!(error.to_string().contains("did not approve"));
    }

    #[tokio::test]
    async fn auto_approve_skips_the_prompt() {
        let policy = Policy::conservative().with_auto_approve(true);
        let permissions = Permissions::new(policy, Arc::new(FixedConfirmer(false)));
        assert!(
            permissions
                .authorize("run_command", &serde_json::json!({"command": "ls"}))
                .await
                .is_ok()
        );
        // Auto-approval never overrides an explicit deny.
        assert!(
            permissions
                .authorize("unknown_tool", &serde_json::json!({}))
                .await
                .is_err()
        );
    }

    #[test]
    fn resolves_paths_inside_the_workspace() {
        let dir = TempDir::new("workspace");
        let workspace = Workspace::new(dir.path()).expect("workspace");
        dir.write("src/main.rs", "fn main() {}");

        assert_eq!(
            workspace.resolve("src/main.rs").expect("inside"),
            workspace.root().join("src/main.rs")
        );
        assert_eq!(
            workspace.resolve("./src/../src/main.rs").expect("inside"),
            workspace.root().join("src/main.rs")
        );
        assert_eq!(workspace.resolve(".").expect("root"), workspace.root());
        assert_eq!(
            workspace.resolve(&workspace.root().join("src").display().to_string()),
            Ok(workspace.root().join("src"))
        );
    }

    #[test]
    fn rejects_parent_directory_escapes() {
        let dir = TempDir::new("escape");
        let workspace = Workspace::new(dir.path()).expect("workspace");

        for attempt in ["..", "../secrets.txt", "src/../../secrets.txt"] {
            let error = workspace.resolve(attempt).expect_err("escapes");
            assert!(
                matches!(error, PermissionError::OutsideWorkspace { .. }),
                "{attempt} produced {error:?}"
            );
        }
    }

    #[test]
    fn rejects_absolute_paths_outside_the_workspace() {
        let dir = TempDir::new("absolute");
        let workspace = Workspace::new(dir.path()).expect("workspace");

        let error = workspace.resolve("/etc/passwd").expect_err("escapes");
        assert!(matches!(error, PermissionError::OutsideWorkspace { .. }));
    }

    #[test]
    fn rejects_empty_and_null_paths() {
        let dir = TempDir::new("empty");
        let workspace = Workspace::new(dir.path()).expect("workspace");
        assert!(matches!(
            workspace.resolve("   "),
            Err(PermissionError::InvalidPath(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escapes() {
        let inside = TempDir::new("symlink-inside");
        let outside = TempDir::new("symlink-outside");
        outside.write("secret.txt", "top secret");

        std::os::unix::fs::symlink(outside.path(), inside.path().join("link"))
            .expect("create symlink");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            inside.path().join("dangling.txt"),
        )
        .expect("create file symlink");
        std::os::unix::fs::symlink(
            outside.path().join("missing.txt"),
            inside.path().join("missing-link.txt"),
        )
        .expect("create dangling symlink");

        let workspace = Workspace::new(inside.path()).expect("workspace");

        let error = workspace.resolve("link/secret.txt").expect_err("escapes");
        assert!(matches!(error, PermissionError::OutsideWorkspace { .. }));

        let error = workspace.resolve("dangling.txt").expect_err("escapes");
        assert!(matches!(error, PermissionError::OutsideWorkspace { .. }));

        // A dangling link cannot be resolved at all and must not be followed.
        assert!(workspace.resolve("missing-link.txt").is_err());
    }

    #[test]
    fn display_uses_workspace_relative_paths() {
        let dir = TempDir::new("display");
        let workspace = Workspace::new(dir.path()).expect("workspace");
        dir.write("a/b.txt", "");
        assert_eq!(
            workspace.display(&workspace.root().join("a/b.txt")),
            "a/b.txt"
        );
        assert_eq!(workspace.display(workspace.root()), ".");
    }
}
