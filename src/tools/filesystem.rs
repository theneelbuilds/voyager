//! Filesystem tools: read, write, edit, list.

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolOutput, ToolSpec, clip, optional_bool,
    optional_str, optional_usize, required_str,
};

/// Maximum bytes to return from a single read.
const MAX_READ_BYTES: usize = 100_000;
/// Maximum bytes to return from a single write/edit confirmation.
const MAX_WRITE_PREVIEW: usize = 5_000;

/// Read a file's contents.
pub struct ReadFile;

impl Tool for ReadFile {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".to_string(),
            description: "Read the contents of a file".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file, relative to workspace root" },
                    "offset": { "type": "integer", "description": "Byte offset to start reading from", "minimum": 0 },
                    "limit": { "type": "integer", "description": "Maximum bytes to read", "minimum": 1 }
                },
                "required": ["path"]
            }),
        }
    }

    fn run<'a>(&'a self, args: &'a serde_json::Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let path = required_str(args, "path")?;
            let offset = optional_usize(args, "offset").unwrap_or(0);
            let limit = optional_usize(args, "limit").unwrap_or(MAX_READ_BYTES);

            let resolved = ctx.resolve(path)?;
            let metadata = fs::metadata(&resolved)
                .map_err(|e| ToolError::new(format!("cannot read file: {e}")))?;

            if !metadata.is_file() {
                return Err(ToolError::new(format!("{path} is not a file")));
            }

            let file_size = metadata.len() as usize;
            let start = offset.min(file_size);
            let end = (start + limit).min(file_size);

            let mut file = fs::File::open(&resolved)
                .map_err(|e| ToolError::new(format!("cannot open file: {e}")))?;
            use std::io::{Read, Seek, SeekFrom};
            file.seek(SeekFrom::Start(start as u64))
                .map_err(|e| ToolError::new(format!("seek failed: {e}")))?;

            let mut buffer = vec![0u8; end - start];
            let bytes_read = file
                .read(&mut buffer)
                .map_err(|e| ToolError::new(format!("read failed: {e}")))?;
            buffer.truncate(bytes_read);

            let content = String::from_utf8_lossy(&buffer).to_string();
            let display_path = ctx.workspace.display(&resolved);

            Ok(ToolOutput::success(format!(
                "File: {display_path} (bytes {start}..{end} of {file_size})\n{content}"
            )))
        })
    }
}

/// Write a file, creating parent directories as needed.
pub struct WriteFile;

impl Tool for WriteFile {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file".to_string(),
            description: "Write content to a file, creating it if it doesn't exist".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file, relative to workspace root" },
                    "content": { "type": "string", "description": "Content to write" },
                    "create_dirs": { "type": "boolean", "description": "Create parent directories if they don't exist", "default": true }
                },
                "required": ["path", "content"]
            }),
        }
    }

    fn run<'a>(&'a self, args: &'a serde_json::Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let path = required_str(args, "path")?;
            let content = required_str(args, "content")?;
            let create_dirs = optional_bool(args, "create_dirs").unwrap_or(true);

            let resolved = ctx.resolve(path)?;

            if let Some(parent) = resolved.parent() {
                if create_dirs {
                    fs::create_dir_all(parent)
                        .map_err(|e| ToolError::new(format!("cannot create directories: {e}")))?;
                } else if !parent.exists() {
                    return Err(ToolError::new(format!(
                        "parent directory does not exist: {}",
                        parent.display()
                    )));
                }
            }

            fs::write(&resolved, content)
                .map_err(|e| ToolError::new(format!("cannot write file: {e}")))?;

            let display_path = ctx.workspace.display(&resolved);
            let preview = clip(content, MAX_WRITE_PREVIEW);

            Ok(ToolOutput::success(format!(
                "Written {display_path} ({} bytes)\n{preview}",
                content.len()
            )))
        })
    }
}

/// Edit a file by replacing exact string matches.
pub struct EditFile;

impl Tool for EditFile {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit_file".to_string(),
            description:
                "Edit a file by replacing an exact string match. Fails if the match is not unique."
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the file, relative to workspace root" },
                    "old_text": { "type": "string", "description": "Exact text to replace" },
                    "new_text": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean", "description": "Replace all occurrences (default: false, fails if not unique)", "default": false }
                },
                "required": ["path", "old_text", "new_text"]
            }),
        }
    }

    fn run<'a>(&'a self, args: &'a serde_json::Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let path = required_str(args, "path")?;
            let old_text = required_str(args, "old_text")?;
            let new_text = required_str(args, "new_text")?;
            let replace_all = optional_bool(args, "replace_all").unwrap_or(false);

            let resolved = ctx.resolve(path)?;

            let content = fs::read_to_string(&resolved)
                .map_err(|e| ToolError::new(format!("cannot read file: {e}")))?;

            if old_text.is_empty() {
                return Err(ToolError::new("old_text cannot be empty"));
            }

            let occurrences = content.matches(old_text).count();
            if occurrences == 0 {
                return Err(ToolError::new(format!(
                    "old_text not found in file (searched for {} bytes)",
                    old_text.len()
                )));
            }
            if occurrences > 1 && !replace_all {
                return Err(ToolError::new(format!(
                    "old_text matches {} locations; use replace_all=true or provide more context to make it unique",
                    occurrences
                )));
            }

            let new_content = if replace_all {
                content.replace(old_text, new_text)
            } else {
                content.replacen(old_text, new_text, 1)
            };

            fs::write(&resolved, &new_content)
                .map_err(|e| ToolError::new(format!("cannot write file: {e}")))?;

            let display_path = ctx.workspace.display(&resolved);
            let preview = clip(&new_content, MAX_WRITE_PREVIEW);

            Ok(ToolOutput::success(format!(
                "Edited {display_path} ({occurrences} occurrence{} replaced)\n{preview}",
                if occurrences == 1 { "" } else { "s" }
            )))
        })
    }
}

/// List directory contents.
pub struct ListDir;

impl Tool for ListDir {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_dir".to_string(),
            description: "List files and directories in a directory".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path to the directory, relative to workspace root (default: .)" },
                    "recursive": { "type": "boolean", "description": "List recursively", "default": false }
                },
                "required": []
            }),
        }
    }

    fn run<'a>(&'a self, args: &'a serde_json::Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let path = optional_str(args, "path").unwrap_or(".");
            let recursive = optional_bool(args, "recursive").unwrap_or(false);

            let resolved = ctx.resolve(path)?;

            let mut entries = Vec::new();

            if recursive {
                walk_dir(&resolved, &resolved, &mut entries)?;
            } else {
                let dir = fs::read_dir(&resolved)
                    .map_err(|e| ToolError::new(format!("cannot read directory: {e}")))?;
                for entry in dir {
                    let entry =
                        entry.map_err(|e| ToolError::new(format!("directory entry error: {e}")))?;
                    let file_type = entry
                        .file_type()
                        .map_err(|e| ToolError::new(format!("file type error: {e}")))?;
                    let name = entry.file_name().to_string_lossy().to_string();
                    let prefix = if file_type.is_dir() { "📁 " } else { "📄 " };
                    entries.push(format!("{prefix}{name}"));
                }
            }

            entries.sort();
            let display_path = ctx.workspace.display(&resolved);
            Ok(ToolOutput::success(format!(
                "Directory: {display_path}\n{}",
                entries.join("\n")
            )))
        })
    }
}

fn walk_dir(root: &Path, current: &Path, entries: &mut Vec<String>) -> Result<(), ToolError> {
    let dir =
        fs::read_dir(current).map_err(|e| ToolError::new(format!("cannot read directory: {e}")))?;
    for entry in dir {
        let entry = entry.map_err(|e| ToolError::new(format!("directory entry error: {e}")))?;
        let file_type = entry
            .file_type()
            .map_err(|e| ToolError::new(format!("file type error: {e}")))?;
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .map_err(|_| ToolError::new("path strip failed"))?;
        let display = relative.to_string_lossy().to_string();
        let prefix = if file_type.is_dir() { "📁 " } else { "📄 " };
        entries.push(format!("{prefix}{display}"));
        if file_type.is_dir() {
            walk_dir(root, &path, entries)?;
        }
    }
    Ok(())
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
    async fn read_file_works() {
        let dir = TempDir::new("read-file");
        dir.write("a.txt", "hello world");
        let ctx = test_context(&dir);

        let tool = ReadFile;
        let args = serde_json::json!({"path": "a.txt"});
        let output = tool.run(&args, &ctx).await.expect("read succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("hello world"));
    }

    #[tokio::test]
    async fn read_file_with_offset_and_limit() {
        let dir = TempDir::new("read-offset");
        dir.write("a.txt", "0123456789");
        let ctx = test_context(&dir);

        let tool = ReadFile;
        let args = serde_json::json!({"path": "a.txt", "offset": 2, "limit": 3});
        let output = tool.run(&args, &ctx).await.expect("read succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("234"));
    }

    #[tokio::test]
    async fn read_file_outside_workspace_fails() {
        let dir = TempDir::new("read-escape");
        let ctx = test_context(&dir);

        let tool = ReadFile;
        let args = serde_json::json!({"path": "../etc/passwd"});
        let error = tool
            .run(&args, &ctx)
            .await
            .expect_err("path escapes workspace");
        assert!(error.message.contains("outside the workspace"));
    }

    #[tokio::test]
    async fn write_file_creates_file() {
        let dir = TempDir::new("write-file");
        let ctx = test_context(&dir);

        let tool = WriteFile;
        let args = serde_json::json!({"path": "new.txt", "content": "new content"});
        let output = tool.run(&args, &ctx).await.expect("write succeeds");
        assert!(!output.is_error);
        assert!(dir.path().join("new.txt").exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("new.txt")).unwrap(),
            "new content"
        );
    }

    #[tokio::test]
    async fn write_file_creates_parent_dirs() {
        let dir = TempDir::new("write-dirs");
        let ctx = test_context(&dir);

        let tool = WriteFile;
        let args = serde_json::json!({"path": "a/b/c.txt", "content": "deep"});
        let output = tool.run(&args, &ctx).await.expect("write succeeds");
        assert!(!output.is_error);
        assert!(dir.path().join("a/b/c.txt").exists());
    }

    #[tokio::test]
    async fn edit_file_replaces_unique_match() {
        let dir = TempDir::new("edit-file");
        dir.write("a.txt", "hello world\nhello again");
        let ctx = test_context(&dir);

        let tool = EditFile;
        let args =
            serde_json::json!({"path": "a.txt", "old_text": "hello world", "new_text": "hi world"});
        let output = tool.run(&args, &ctx).await.expect("edit succeeds");
        assert!(!output.is_error);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hi world\nhello again"
        );
    }

    #[tokio::test]
    async fn edit_file_fails_on_non_unique() {
        let dir = TempDir::new("edit-nonunique");
        dir.write("a.txt", "hello world\nhello again");
        let ctx = test_context(&dir);

        let tool = EditFile;
        let args = serde_json::json!({"path": "a.txt", "old_text": "hello", "new_text": "hi"});
        let error = tool
            .run(&args, &ctx)
            .await
            .expect_err("match is not unique");
        assert!(error.message.contains("matches 2 locations"));
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello world\nhello again",
            "file must not change on a failed edit"
        );
    }

    #[tokio::test]
    async fn edit_file_replace_all() {
        let dir = TempDir::new("edit-replace-all");
        dir.write("a.txt", "hello world\nhello again");
        let ctx = test_context(&dir);

        let tool = EditFile;
        let args = serde_json::json!({"path": "a.txt", "old_text": "hello", "new_text": "hi", "replace_all": true});
        let output = tool.run(&args, &ctx).await.expect("edit succeeds");
        assert!(!output.is_error);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hi world\nhi again"
        );
    }

    #[tokio::test]
    async fn edit_file_fails_on_missing() {
        let dir = TempDir::new("edit-missing");
        dir.write("a.txt", "hello world");
        let ctx = test_context(&dir);

        let tool = EditFile;
        let args = serde_json::json!({"path": "a.txt", "old_text": "goodbye", "new_text": "hi"});
        let error = tool.run(&args, &ctx).await.expect_err("text is missing");
        assert!(error.message.contains("not found"));
    }

    #[tokio::test]
    async fn list_dir_works() {
        let dir = TempDir::new("list-dir");
        dir.write("a.txt", "a");
        dir.write("b.txt", "b");
        fs::create_dir(dir.path().join("sub")).unwrap();
        dir.write("sub/c.txt", "c");
        let ctx = test_context(&dir);

        let tool = ListDir;
        let args = serde_json::json!({"path": "."});
        let output = tool.run(&args, &ctx).await.expect("list succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("a.txt"));
        assert!(output.content.contains("b.txt"));
        assert!(output.content.contains("sub"));
    }

    #[tokio::test]
    async fn list_dir_recursive() {
        let dir = TempDir::new("list-recursive");
        dir.write("a.txt", "a");
        fs::create_dir(dir.path().join("sub")).unwrap();
        dir.write("sub/b.txt", "b");
        let ctx = test_context(&dir);

        let tool = ListDir;
        let args = serde_json::json!({"path": ".", "recursive": true});
        let output = tool.run(&args, &ctx).await.expect("list succeeds");
        assert!(!output.is_error);
        assert!(output.content.contains("a.txt"));
        assert!(output.content.contains("sub/b.txt"));
    }
}
