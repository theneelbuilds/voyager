//! Shell tool: run commands with timeout, cancellation, and output capture.
//!
//! Commands are executed directly from an argv vector whenever possible; the
//! optional `shell` flag is the only path that goes through `sh -c`/`cmd /C`.
//! Command, working directory, exit code, stdout and stderr are reported
//! separately, and both output streams are bounded.

use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolOutput, ToolSpec, optional_bool, optional_str,
    optional_usize, required_str,
};

/// Default command timeout in seconds.
const DEFAULT_COMMAND_TIMEOUT: u64 = 120;
/// Maximum output bytes captured per stream.
const MAX_OUTPUT_BYTES: usize = 50_000;

/// Run a shell command.
pub struct RunCommand;

impl Tool for RunCommand {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "run_command".to_string(),
            description: "Execute a command and capture stdout, stderr, and exit code".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Program to run (e.g. \"cargo\")" },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Arguments as separate strings (preferred over shell parsing)" },
                    "cwd": { "type": "string", "description": "Working directory inside the workspace (default: workspace root)" },
                    "timeout": { "type": "integer", "description": "Timeout in seconds (default: 120)", "minimum": 1 },
                    "shell": { "type": "boolean", "description": "Run via `sh -c` (or `cmd /C`), enabling pipes and redirection; default: false" }
                },
                "required": ["command"]
            }),
        }
    }

    fn run<'a>(&'a self, args: &'a serde_json::Value, ctx: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let command = required_str(args, "command")?;
            if command.trim().is_empty() {
                return Err(ToolError::new("command cannot be empty"));
            }
            let args_vec: Vec<String> = args
                .get("args")
                .and_then(|value| value.as_array())
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let cwd = optional_str(args, "cwd").unwrap_or(".");
            let timeout_secs =
                optional_usize(args, "timeout").unwrap_or(DEFAULT_COMMAND_TIMEOUT as usize) as u64;
            let use_shell = optional_bool(args, "shell").unwrap_or(false);

            let resolved_cwd = ctx.resolve(cwd)?;
            let display_command = render_command(command, &args_vec);

            let mut process = if use_shell {
                shell_command(&display_command)
            } else {
                let mut process = Command::new(command);
                process.args(&args_vec);
                process
            };

            process
                .current_dir(&resolved_cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            let mut child = process.spawn().map_err(|error| {
                ToolError::new(format!("failed to spawn `{display_command}`: {error}"))
            })?;

            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| ToolError::new("failed to capture stdout"))?;
            let stderr = child
                .stderr
                .take()
                .ok_or_else(|| ToolError::new("failed to capture stderr"))?;

            let stdout_task = tokio::spawn(capture(stdout, MAX_OUTPUT_BYTES));
            let stderr_task = tokio::spawn(capture(stderr, MAX_OUTPUT_BYTES));

            let status = tokio::select! {
                biased;
                _ = ctx.cancellation.cancelled() => {
                    let _ = child.kill().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    return Err(ToolError::new("command was cancelled"));
                }
                _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => {
                    let _ = child.kill().await;
                    stdout_task.abort();
                    stderr_task.abort();
                    return Err(ToolError::new(format!(
                        "command timed out after {timeout_secs} seconds"
                    )));
                }
                status = child.wait() => status.map_err(|error| {
                    ToolError::new(format!("waiting for `{display_command}` failed: {error}"))
                })?,
            };

            let stdout = stdout_task
                .await
                .map_err(|error| ToolError::new(format!("stdout reader failed: {error}")))?;
            let stderr = stderr_task
                .await
                .map_err(|error| ToolError::new(format!("stderr reader failed: {error}")))?;

            let exit_code = status.code().unwrap_or(-1);
            let display_cwd = ctx.workspace.display(&resolved_cwd);

            let mut output =
                format!("Command: {display_command}\nCWD: {display_cwd}\nExit code: {exit_code}\n");
            append_stream(&mut output, "Stdout", &stdout);
            append_stream(&mut output, "Stderr", &stderr);

            if exit_code == 0 {
                Ok(ToolOutput::success(output))
            } else {
                Ok(ToolOutput::error(output))
            }
        })
    }
}

/// Render a command and its arguments for logs and tool output.
fn render_command(command: &str, args: &[String]) -> String {
    if args.is_empty() {
        command.to_string()
    } else {
        format!("{command} {}", args.join(" "))
    }
}

#[cfg(unix)]
fn shell_command(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);
    command
}

#[cfg(windows)]
fn shell_command(script: &str) -> Command {
    let mut command = Command::new("cmd");
    command.arg("/C").arg(script);
    command
}

/// Captured bytes plus whether the stream exceeded the capture limit.
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Drain `reader` to EOF, keeping at most `limit` bytes.
///
/// Reading continues after the limit so the child process cannot block on a
/// full pipe; excess bytes are discarded and flagged as truncated.
async fn capture<R>(mut reader: R, limit: usize) -> Captured
where
    R: AsyncRead + Unpin,
{
    let mut bytes = Vec::with_capacity(limit.min(8192));
    let mut chunk = [0u8; 8192];
    let mut truncated = false;

    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(read) => {
                let remaining = limit.saturating_sub(bytes.len());
                let keep = remaining.min(read);
                bytes.extend_from_slice(&chunk[..keep]);
                if keep < read {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }

    Captured { bytes, truncated }
}

fn append_stream(output: &mut String, label: &str, stream: &Captured) {
    if stream.bytes.is_empty() && !stream.truncated {
        return;
    }

    output.push_str(label);
    output.push_str(":\n");
    let text = String::from_utf8_lossy(&stream.bytes);
    output.push_str(&text);
    if !text.ends_with('\n') {
        output.push('\n');
    }
    if stream.truncated {
        output.push_str("... [truncated]\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{Permissions, Policy, TerminalConfirmer};
    use crate::test_support::TempDir;
    use std::fs;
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
    async fn run_command_simple() {
        let dir = TempDir::new("shell-simple");
        let ctx = test_context(&dir);

        let output = RunCommand
            .run(
                &serde_json::json!({"command": "echo", "args": ["hello world"]}),
                &ctx,
            )
            .await
            .expect("command runs");
        assert!(!output.is_error);
        assert!(output.content.contains("hello world"));
        assert!(output.content.contains("Exit code: 0"));
        assert!(output.content.contains("Stdout:"));
    }

    #[tokio::test]
    async fn run_command_with_args_array() {
        let dir = TempDir::new("shell-args");
        let ctx = test_context(&dir);

        let output = RunCommand
            .run(
                &serde_json::json!({"command": "printf", "args": ["%s", "test123"]}),
                &ctx,
            )
            .await
            .expect("command runs");
        assert!(!output.is_error);
        assert!(output.content.contains("test123"));
    }

    #[tokio::test]
    async fn run_command_captures_stderr_separately() {
        let dir = TempDir::new("shell-stderr");
        let ctx = test_context(&dir);

        #[cfg(unix)]
        let args = serde_json::json!({"command": "sh", "args": ["-c", "echo stderr >&2"]});
        #[cfg(windows)]
        let args = serde_json::json!({"command": "cmd", "args": ["/C", "echo stderr >&2"]});

        let output = RunCommand.run(&args, &ctx).await.expect("command runs");
        assert!(output.content.contains("stderr"));
        assert!(output.content.contains("Stderr:"));
    }

    #[tokio::test]
    async fn run_command_nonzero_exit_is_error() {
        let dir = TempDir::new("shell-nonzero");
        let ctx = test_context(&dir);

        #[cfg(unix)]
        let args = serde_json::json!({"command": "sh", "args": ["-c", "exit 42"]});
        #[cfg(windows)]
        let args = serde_json::json!({"command": "cmd", "args": ["/C", "exit 42"]});

        let output = RunCommand.run(&args, &ctx).await.expect("command runs");
        assert!(output.is_error);
        assert!(output.content.contains("Exit code: 42"));
    }

    #[tokio::test]
    async fn run_command_timeout_kills_the_command() {
        let dir = TempDir::new("shell-timeout");
        let ctx = test_context(&dir);

        #[cfg(unix)]
        let args = serde_json::json!({"command": "sleep", "args": ["10"], "timeout": 1});
        #[cfg(windows)]
        let args =
            serde_json::json!({"command": "ping", "args": ["-n", "10", "127.0.0.1"], "timeout": 1});

        let error = RunCommand
            .run(&args, &ctx)
            .await
            .expect_err("command should time out");
        assert!(error.message.contains("timed out"));
    }

    #[tokio::test]
    async fn cancellation_kills_the_command() {
        let dir = TempDir::new("shell-cancelled");
        let ctx = test_context(&dir);
        let cancellation = ctx.cancellation.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancellation.cancel();
        });

        #[cfg(unix)]
        let args = serde_json::json!({"command": "sleep", "args": ["10"], "timeout": 30});
        #[cfg(windows)]
        let args = serde_json::json!({"command": "ping", "args": ["-n", "10", "127.0.0.1"], "timeout": 30});

        let error = RunCommand
            .run(&args, &ctx)
            .await
            .expect_err("command should be cancelled");
        assert!(error.message.contains("cancelled"));
    }

    #[tokio::test]
    async fn run_command_custom_cwd() {
        let dir = TempDir::new("shell-cwd");
        fs::create_dir(dir.path().join("sub")).unwrap();
        let ctx = test_context(&dir);

        #[cfg(unix)]
        let args = serde_json::json!({"command": "pwd", "cwd": "sub"});
        #[cfg(windows)]
        let args = serde_json::json!({"command": "cd", "cwd": "sub"});

        let output = RunCommand.run(&args, &ctx).await.expect("command runs");
        assert!(!output.is_error);
        assert!(output.content.contains("sub"));
    }

    #[tokio::test]
    async fn run_command_rejects_cwd_outside_workspace() {
        let dir = TempDir::new("shell-escape");
        let ctx = test_context(&dir);

        let error = RunCommand
            .run(&serde_json::json!({"command": "pwd", "cwd": "../"}), &ctx)
            .await
            .expect_err("cwd escapes workspace");
        assert!(error.message.contains("outside the workspace"));
    }

    #[tokio::test]
    async fn run_command_output_truncation_is_flagged() {
        let dir = TempDir::new("shell-truncate");
        let ctx = test_context(&dir);

        #[cfg(unix)]
        let args = serde_json::json!({"command": "sh", "args": ["-c", "for i in {1..10000}; do echo line$i; done"]});
        #[cfg(windows)]
        let args = serde_json::json!({"command": "cmd", "args": ["/C", "for /L %i in (1,1,10000) do echo line%i"]});

        let output = RunCommand.run(&args, &ctx).await.expect("command runs");
        assert!(!output.is_error);
        assert!(output.content.contains("[truncated]"));
    }

    #[tokio::test]
    async fn shell_mode_runs_a_pipeline() {
        let dir = TempDir::new("shell-pipeline");
        let ctx = test_context(&dir);

        #[cfg(unix)]
        let args = serde_json::json!({"command": "echo piped | tr a-z A-Z", "shell": true});
        #[cfg(windows)]
        let args = serde_json::json!({"command": "echo piped", "shell": true});

        let output = RunCommand.run(&args, &ctx).await.expect("command runs");
        assert!(!output.is_error);
        assert!(output.content.contains("PIPED") || output.content.contains("piped"));
    }
}
