//! Per-tool permission policy and the interactive confirmation prompt.
//!
//! The policy is intentionally conservative: reading inside the workspace is
//! allowed, anything that writes or executes asks the user, and tools that are
//! not explicitly known are denied.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::io::{self, Write};
use std::pin::Pin;

use serde::Deserialize;

/// Boxed future used by [`Confirmer`] so the trait stays object safe.
pub type ConfirmFuture<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// What the policy allows for a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    /// Run without asking.
    Allow,
    /// Ask the user before running.
    Ask,
    /// Never run.
    Deny,
}

impl Decision {
    /// Lowercase name used in logs and configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolved per-tool permission policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    decisions: BTreeMap<String, Decision>,
    default: Decision,
    auto_approve: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self::conservative()
    }
}

impl Policy {
    /// Conservative defaults: reads allowed, writes and shell ask, unknown deny.
    pub fn conservative() -> Self {
        let decisions = [
            ("read_file", Decision::Allow),
            ("list_dir", Decision::Allow),
            ("grep", Decision::Allow),
            ("find_files", Decision::Allow),
            ("write_file", Decision::Ask),
            ("edit_file", Decision::Ask),
            ("run_command", Decision::Ask),
        ]
        .into_iter()
        .map(|(tool, decision)| (tool.to_string(), decision))
        .collect();

        Self {
            decisions,
            default: Decision::Deny,
            auto_approve: false,
        }
    }

    /// Build a policy from configuration.
    pub fn with_overrides(
        auto_approve: bool,
        default: Option<Decision>,
        overrides: BTreeMap<String, Decision>,
    ) -> Self {
        let mut policy = Self::conservative();
        policy.auto_approve = auto_approve;
        if let Some(default) = default {
            policy.default = default;
        }
        for (tool, decision) in overrides {
            policy.decisions.insert(tool, decision);
        }
        policy
    }

    /// Decision for `tool`.
    pub fn decision(&self, tool: &str) -> Decision {
        self.decisions.get(tool).copied().unwrap_or(self.default)
    }

    /// Whether `Ask` decisions are approved automatically.
    pub fn auto_approve(&self) -> bool {
        self.auto_approve
    }

    /// Enable or disable automatic approval of `Ask` decisions.
    pub fn with_auto_approve(mut self, auto_approve: bool) -> Self {
        self.auto_approve = auto_approve;
        self
    }
}

/// Asks the user to approve a tool invocation that the policy marks as `Ask`.
pub trait Confirmer: Send + Sync {
    /// Return `true` to allow the call. Any failure must return `false`.
    fn confirm<'a>(&'a self, tool: &'a str, preview: &'a str) -> ConfirmFuture<'a>;
}

/// Reads a `y`/`n` answer from stdin, failing closed on EOF or errors.
#[derive(Debug, Clone, Copy, Default)]
pub struct TerminalConfirmer;

impl Confirmer for TerminalConfirmer {
    fn confirm<'a>(&'a self, tool: &'a str, preview: &'a str) -> ConfirmFuture<'a> {
        Box::pin(async move {
            let tool = tool.to_string();
            let preview = preview.to_string();
            tokio::task::spawn_blocking(move || {
                print!("\nAllow `{tool}` {preview}? [y/N] ");
                if io::stdout().flush().is_err() {
                    return false;
                }
                let mut answer = String::new();
                match io::stdin().read_line(&mut answer) {
                    // EOF (no interactive input available) fails closed.
                    Ok(0) => false,
                    Ok(_) => matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
                    Err(_) => false,
                }
            })
            .await
            .unwrap_or(false)
        })
    }
}

/// Short, single-line rendering of tool arguments for prompts and logs.
pub(crate) fn preview_arguments(args: &serde_json::Value) -> String {
    let rendered = args.to_string();
    const LIMIT: usize = 120;
    match rendered.char_indices().nth(LIMIT) {
        Some((position, _)) => format!("{}…", &rendered[..position]),
        None => rendered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conservative_defaults() {
        let policy = Policy::conservative();
        assert_eq!(policy.decision("read_file"), Decision::Allow);
        assert_eq!(policy.decision("list_dir"), Decision::Allow);
        assert_eq!(policy.decision("grep"), Decision::Allow);
        assert_eq!(policy.decision("find_files"), Decision::Allow);
        assert_eq!(policy.decision("write_file"), Decision::Ask);
        assert_eq!(policy.decision("edit_file"), Decision::Ask);
        assert_eq!(policy.decision("run_command"), Decision::Ask);
        assert_eq!(policy.decision("delete_everything"), Decision::Deny);
        assert!(!policy.auto_approve());
    }

    #[test]
    fn overrides_apply() {
        let mut overrides = BTreeMap::new();
        overrides.insert("write_file".to_string(), Decision::Deny);
        let policy = Policy::with_overrides(true, Some(Decision::Ask), overrides);

        assert_eq!(policy.decision("write_file"), Decision::Deny);
        assert_eq!(policy.decision("unknown_tool"), Decision::Ask);
        assert_eq!(policy.decision("read_file"), Decision::Allow);
        assert!(policy.auto_approve());
        assert!(!policy.with_auto_approve(false).auto_approve());
    }

    #[test]
    fn decision_display_matches_config_syntax() {
        assert_eq!(Decision::Allow.to_string(), "allow");
        assert_eq!(Decision::Ask.to_string(), "ask");
        assert_eq!(Decision::Deny.to_string(), "deny");
    }

    #[test]
    fn preview_is_truncated_to_one_line_length() {
        let args = serde_json::json!({ "path": "x".repeat(200) });
        let preview = preview_arguments(&args);
        assert!(preview.chars().count() <= 121);
        assert!(preview.ends_with('…'));
        assert_eq!(preview_arguments(&serde_json::json!({})), "{}");
    }
}
