//! Search tools: literal content search and wildcard file-name search.
//!
//! Both are implemented with the standard library only: content search is a
//! case-aware substring scan, and file-name search uses a small `*`/`?` glob
//! matcher. No regex engine is required.

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolOutput, ToolSpec, clip, optional_bool,
    optional_str, optional_usize, required_str,
};

/// Maximum results to return from a search.
const MAX_SEARCH_RESULTS: usize = 100;
/// Maximum lines per file in a content search.
const MAX_LINES_PER_FILE: usize = 50;
/// Maximum bytes of context per match.
const MAX_MATCH_CONTEXT: usize = 200;

/// Search for a literal string in file contents.
pub struct Grep;

impl Tool for Grep {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".to_string(),
            description: "Search for a literal string in file contents within the workspace"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Literal text to search for" },
                    "path": { "type": "string", "description": "Directory or file to search (default: workspace root)" },
                    "include": { "type": "string", "description": "Glob pattern for files to include (e.g. \"*.rs\")" },
                    "case_sensitive": { "type": "boolean", "description": "Case-sensitive search (default: false)" },
                    "max_results": { "type": "integer", "description": "Maximum results to return", "minimum": 1, "default": 100 }
                },
                "required": ["pattern"]
            }),
        }
    }

    fn run<'a>(&'a self, args: &'a serde_json::Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let pattern = required_str(args, "pattern")?;
            if pattern.is_empty() {
                return Err(ToolError::new("pattern cannot be empty"));
            }
            let path = optional_str(args, "path").unwrap_or(".");
            let include = optional_str(args, "include");
            let case_sensitive = optional_bool(args, "case_sensitive").unwrap_or(false);
            let max_results = optional_usize(args, "max_results").unwrap_or(MAX_SEARCH_RESULTS);

            let resolved = ctx.resolve(path)?;
            let needle = if case_sensitive {
                pattern.to_string()
            } else {
                pattern.to_lowercase()
            };

            let mut results = Vec::new();
            let mut total_matches = 0;
            grep_path(
                &resolved,
                &needle,
                case_sensitive,
                include,
                max_results,
                &mut results,
                &mut total_matches,
                ctx,
            )?;

            if results.is_empty() {
                return Ok(ToolOutput::success(format!(
                    "No matches for pattern: {pattern}"
                )));
            }

            let display_path = ctx.workspace.display(&resolved);
            Ok(ToolOutput::success(format!(
                "Found {total_matches} match{} in {display_path} (showing {}):\n{}",
                if total_matches == 1 { "" } else { "es" },
                results.len(),
                results.join("\n")
            )))
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn grep_path(
    path: &Path,
    needle: &str,
    case_sensitive: bool,
    include: Option<&str>,
    max_results: usize,
    results: &mut Vec<String>,
    total_matches: &mut usize,
    ctx: &ToolContext,
) -> Result<(), ToolError> {
    if results.len() >= max_results {
        return Ok(());
    }

    let metadata = fs::metadata(path)
        .map_err(|error| ToolError::new(format!("cannot inspect {}: {error}", path.display())))?;

    if metadata.is_file() {
        grep_file(
            path,
            needle,
            case_sensitive,
            max_results,
            results,
            total_matches,
            ctx,
        )?;
        return Ok(());
    }

    let dir = fs::read_dir(path)
        .map_err(|error| ToolError::new(format!("cannot read directory: {error}")))?;
    for entry in dir {
        if results.len() >= max_results {
            break;
        }
        let entry =
            entry.map_err(|error| ToolError::new(format!("directory entry error: {error}")))?;
        let file_type = entry
            .file_type()
            .map_err(|error| ToolError::new(format!("file type error: {error}")))?;
        let child = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();

        if file_type.is_dir() {
            if is_ignored_dir(&name) {
                continue;
            }
            grep_path(
                &child,
                needle,
                case_sensitive,
                include,
                max_results,
                results,
                total_matches,
                ctx,
            )?;
        } else if file_type.is_file() {
            if include.is_some_and(|pattern| !glob_match(pattern, &name)) {
                continue;
            }
            grep_file(
                &child,
                needle,
                case_sensitive,
                max_results,
                results,
                total_matches,
                ctx,
            )?;
        }
    }
    Ok(())
}

fn grep_file(
    path: &Path,
    needle: &str,
    case_sensitive: bool,
    max_results: usize,
    results: &mut Vec<String>,
    total_matches: &mut usize,
    ctx: &ToolContext,
) -> Result<(), ToolError> {
    // Unreadable and binary files are skipped rather than failing the search.
    let Ok(content) = fs::read_to_string(path) else {
        return Ok(());
    };

    let display = ctx.workspace.display(path);
    let mut file_matches = 0;

    for (line_index, line) in content.lines().enumerate() {
        if results.len() >= max_results {
            break;
        }
        let matched = if case_sensitive {
            line.contains(needle)
        } else {
            line.to_lowercase().contains(needle)
        };
        if !matched {
            continue;
        }

        *total_matches += 1;
        file_matches += 1;
        if file_matches <= MAX_LINES_PER_FILE {
            let preview = clip(line, MAX_MATCH_CONTEXT);
            results.push(format!("{display}:{}: {preview}", line_index + 1));
        }
    }
    Ok(())
}

/// Find files by a wildcard name pattern.
pub struct FindFiles;

impl Tool for FindFiles {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find_files".to_string(),
            description: "Find files by name pattern within the workspace".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Glob pattern to match file names (e.g. \"*.rs\", \"test_*\", \"main.?s\")" },
                    "path": { "type": "string", "description": "Directory to search (default: workspace root)" },
                    "max_results": { "type": "integer", "description": "Maximum results to return", "minimum": 1, "default": 100 }
                },
                "required": ["pattern"]
            }),
        }
    }

    fn run<'a>(&'a self, args: &'a serde_json::Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let pattern = required_str(args, "pattern")?;
            if pattern.is_empty() {
                return Err(ToolError::new("pattern cannot be empty"));
            }
            let path = optional_str(args, "path").unwrap_or(".");
            let max_results = optional_usize(args, "max_results").unwrap_or(MAX_SEARCH_RESULTS);

            let resolved = ctx.resolve(path)?;

            let mut results = Vec::new();
            find_path(&resolved, pattern, max_results, &mut results, ctx)?;

            if results.is_empty() {
                return Ok(ToolOutput::success(format!(
                    "No files matching pattern: {pattern}"
                )));
            }

            let display_path = ctx.workspace.display(&resolved);
            Ok(ToolOutput::success(format!(
                "Found {} file{} in {display_path}:\n{}",
                results.len(),
                if results.len() == 1 { "" } else { "s" },
                results.join("\n")
            )))
        })
    }
}

fn find_path(
    path: &Path,
    pattern: &str,
    max_results: usize,
    results: &mut Vec<String>,
    ctx: &ToolContext,
) -> Result<(), ToolError> {
    if results.len() >= max_results {
        return Ok(());
    }

    let metadata = fs::metadata(path)
        .map_err(|error| ToolError::new(format!("cannot inspect {}: {error}", path.display())))?;
    if metadata.is_file() {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        if glob_match(pattern, &name) {
            results.push(ctx.workspace.display(path));
        }
        return Ok(());
    }

    let dir = fs::read_dir(path)
        .map_err(|error| ToolError::new(format!("cannot read directory: {error}")))?;
    for entry in dir {
        if results.len() >= max_results {
            break;
        }
        let entry =
            entry.map_err(|error| ToolError::new(format!("directory entry error: {error}")))?;
        let file_type = entry
            .file_type()
            .map_err(|error| ToolError::new(format!("file type error: {error}")))?;
        let child = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();

        if file_type.is_dir() {
            if is_ignored_dir(&name) {
                continue;
            }
            find_path(&child, pattern, max_results, results, ctx)?;
        } else if file_type.is_file() && glob_match(pattern, &name) {
            results.push(ctx.workspace.display(&child));
        }
    }
    Ok(())
}

/// Directories never descended into by default.
fn is_ignored_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "target" | "node_modules")
}

/// Match a file name against a `*`/`?` glob. `*` matches any run, `?` one
/// character. Character classes are deliberately not supported.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    let mut pattern_index = 0;
    let mut text_index = 0;
    let mut star_index = None;
    let mut star_text_index = 0;

    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == b'?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            star_index = Some(pattern_index);
            star_text_index = text_index;
            pattern_index += 1;
        } else if let Some(star) = star_index {
            pattern_index = star + 1;
            star_text_index += 1;
            text_index = star_text_index;
        } else {
            return false;
        }
    }

    while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{Permissions, Policy, TerminalConfirmer};
    use crate::test_support::TempDir;
    use std::sync::Arc;

    fn test_context(dir: &TempDir) -> ToolContext {
        let workspace = crate::permissions::Workspace::new(dir.path()).expect("workspace");
        let policy = Policy::conservative().with_auto_approve(true);
        let permissions = Arc::new(Permissions::new(policy, Arc::new(TerminalConfirmer)));
        ToolContext::new(
            workspace,
            permissions,
            crate::agent::state::Cancellation::new(),
        )
    }

    #[tokio::test]
    async fn grep_finds_literal_text() {
        let dir = TempDir::new("grep-test");
        dir.write("a.txt", "hello world\nfoo bar");
        dir.write("b.rs", "fn main() {\n    println!(\"hello\");\n}");
        fs::create_dir(dir.path().join("sub")).unwrap();
        dir.write("sub/c.txt", "hello again");
        let ctx = test_context(&dir);

        let output = Grep
            .run(&serde_json::json!({"pattern": "hello"}), &ctx)
            .await
            .expect("grep succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("hello world"));
        assert!(output.content.contains("hello again"));
        assert!(output.content.contains("println"));
    }

    #[tokio::test]
    async fn grep_is_case_insensitive_by_default() {
        let dir = TempDir::new("grep-case");
        dir.write("a.txt", "Hello World");
        let ctx = test_context(&dir);

        let output = Grep
            .run(&serde_json::json!({"pattern": "hello"}), &ctx)
            .await
            .expect("grep succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("Hello World"));
    }

    #[tokio::test]
    async fn grep_case_sensitive_option() {
        let dir = TempDir::new("grep-case-sensitive");
        dir.write("a.txt", "Hello World");
        let ctx = test_context(&dir);

        let output = Grep
            .run(
                &serde_json::json!({"pattern": "hello", "case_sensitive": true}),
                &ctx,
            )
            .await
            .expect("grep succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("No matches"));
    }

    #[tokio::test]
    async fn grep_with_include_pattern() {
        let dir = TempDir::new("grep-include");
        dir.write("a.txt", "hello");
        dir.write("b.rs", "hello");
        let ctx = test_context(&dir);

        let output = Grep
            .run(
                &serde_json::json!({"pattern": "hello", "include": "*.rs"}),
                &ctx,
            )
            .await
            .expect("grep succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("b.rs"));
        assert!(!output.content.contains("a.txt"));
    }

    #[tokio::test]
    async fn grep_respects_max_results() {
        let dir = TempDir::new("grep-max");
        for index in 0..200 {
            dir.write(&format!("file{index}.txt"), "match");
        }
        let ctx = test_context(&dir);

        let output = Grep
            .run(
                &serde_json::json!({"pattern": "match", "max_results": 5}),
                &ctx,
            )
            .await
            .expect("grep succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("showing 5"));
    }

    #[tokio::test]
    async fn find_files_by_pattern() {
        let dir = TempDir::new("find-test");
        dir.write("a.txt", "a");
        dir.write("b.rs", "b");
        dir.write("test_c.rs", "c");
        fs::create_dir(dir.path().join("sub")).unwrap();
        dir.write("sub/d.rs", "d");
        let ctx = test_context(&dir);

        let output = FindFiles
            .run(&serde_json::json!({"pattern": "*.rs"}), &ctx)
            .await
            .expect("find succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("b.rs"));
        assert!(output.content.contains("test_c.rs"));
        assert!(output.content.contains("sub/d.rs"));
        assert!(!output.content.contains("a.txt"));
    }

    #[tokio::test]
    async fn find_files_respects_max_results() {
        let dir = TempDir::new("find-max");
        for index in 0..200 {
            dir.write(&format!("file{index}.rs"), "x");
        }
        let ctx = test_context(&dir);

        let output = FindFiles
            .run(
                &serde_json::json!({"pattern": "*.rs", "max_results": 5}),
                &ctx,
            )
            .await
            .expect("find succeeds");
        assert!(!output.is_error);
        assert_eq!(
            output
                .content
                .lines()
                .filter(|line| line.ends_with(".rs"))
                .count(),
            5
        );
    }

    #[tokio::test]
    async fn find_files_empty_result() {
        let dir = TempDir::new("find-empty");
        dir.write("a.txt", "a");
        let ctx = test_context(&dir);

        let output = FindFiles
            .run(&serde_json::json!({"pattern": "*.rs"}), &ctx)
            .await
            .expect("find succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("No files matching"));
    }

    #[test]
    fn glob_matching_handles_star_and_question_mark() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(glob_match("*.rs", ".rs"));
        assert!(!glob_match("*.rs", "main.rs.bak"));
        assert!(glob_match("test_*", "test_one"));
        assert!(glob_match("main.?s", "main.rs"));
        assert!(!glob_match("main.?s", "main.rsx"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
    }
}
