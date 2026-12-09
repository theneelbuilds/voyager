# Voyager: Lightweight Rust Agent Harness

voyager is a fast, tiny, free and open-source AI coding agent for your terminal, written in Rust.

Build a lightweight, modular, and efficient AI agent harness CLI in Rust.

The goal is to create a minimal coding agent similar in core functionality to Claude Code, OpenCode, and Codex CLI, without inheriting their complexity or dependency overhead.

## Status

Phases 1–5 are implemented: CLI, configuration, the provider abstraction and an
OpenAI-compatible streaming provider, the agent execution loop, the filesystem,
search and shell tools with workspace boundaries and permissions, context
management with compaction, and JSON session persistence. The remaining
providers and advanced features are not implemented yet.

```bash
voyager "explain src/main.rs"      # one-shot, streams the answer
voyager chat                       # interactive session
voyager --auto-approve "fix tests" # approve writes/shell without prompting
voyager --list-sessions            # show saved sessions
voyager --resume SESSION_ID        # continue a saved session
voyager --resume SESSION_ID "and add tests"  # one follow-up prompt
voyager --help
```

One-shot and chat modes stream model text and print one line per tool call. The
agent can read, write, edit and list files, search contents and file names, and
run commands. Every tool call goes through the permission gate; command output
is bounded and failed or malformed calls are returned to the model as errors.

## Context and sessions

Before each request the agent discovers `AGENTS.md` from the user config
directory (`$XDG_CONFIG_HOME/voyager/AGENTS.md`) and from the project hierarchy,
walking from the detected project root down to the current directory.
Instructions are injected once and refreshed in place. The system message also
lists files read, modified, and created during the session.

Context size is estimated as characters / 4. When the conversation exceeds the
budget, the agent first trims obsolete tool output, then summarizes older turns
through the model. Summaries preserve task goals, constraints, decisions, and
relevant file and tool state; a deterministic fallback is used if summarization
fails.

Sessions are stored as one JSON file per session in the platform user data
directory. Writes are atomic (temporary file plus rename), the previous version
is kept as a backup, and an interrupted run is autosaved after each turn and
tool result. If the main file is truncated, loading falls back to the backup.
Set `VOYAGER_DATA_DIR` to override the session directory.

## Configuration

Settings load from, in increasing priority: built-in defaults, a JSON config
file, environment variables, then command-line flags.

The config file is `%APPDATA%\voyager\config.json` on Windows and
`$XDG_CONFIG_HOME/voyager/config.json` (default `~/.config/voyager/config.json`)
elsewhere. Every field is optional:

```json
{
  "provider": "openai",
  "model": "gpt-4o-mini",
  "base_url": "https://api.openai.com/v1",
  "timeout": 120,
  "max_iterations": 25,
  "max_context_tokens": 32000,
  "auto_approve": false,
  "permissions": {
    "run_command": "ask",
    "write_file": "ask",
    "edit_file": "ask"
  },
  "default_permission": "deny"
}
```

Permission decisions are `allow`, `ask` or `deny`. The defaults are
conservative: reads and searches are allowed, writes and `run_command` ask, and
unknown tools are denied. `auto_approve` (or `--auto-approve`) only skips the
prompt for `ask` tools; it never overrides an explicit `deny`. Paths are
canonicalized and confined to the workspace, including `..` and symlink
escapes.

| Variable               | Purpose                                    |
| ---------------------- | ------------------------------------------ |
| `VOYAGER_PROVIDER`     | Provider name (`openai`)                   |
| `VOYAGER_MODEL`        | Model identifier                           |
| `VOYAGER_BASE_URL`     | API base URL of the OpenAI-compatible API  |
| `VOYAGER_TIMEOUT`      | Connection and stream idle timeout, secs   |
| `VOYAGER_MAX_ITERATIONS` | Agent loop iteration cap                 |
| `VOYAGER_MAX_CONTEXT_TOKENS` | Estimated context budget (chars / 4)  |
| `VOYAGER_AUTO_APPROVE` | `true`/`false`, skip prompts for `ask` tools |
| `VOYAGER_DATA_DIR`     | Override the session directory             |
| `VOYAGER_API_KEY`      | API key (falls back to `OPENAI_API_KEY`)   |

API keys are read from the environment only; they are never written to the
config file, printed in `--debug` output or included in error messages.

## Providers

Set `VOYAGER_PROVIDER` (or `--provider`) to one of `openai`, `openrouter`,
`anthropic`, or `ollama`. API keys come from the environment only.

```bash
# OpenAI (default)
export OPENAI_API_KEY=sk-...
./target/release/voyager --provider openai --model gpt-4o-mini

# OpenRouter
export OPENROUTER_API_KEY=sk-or-...
VOYAGER_BASE_URL=https://openrouter.ai/api/v1 ./target/release/voyager --provider openrouter --model openai/gpt-4o-mini

# Anthropic
export ANTHROPIC_API_KEY=sk-ant-...
./target/release/voyager --provider anthropic --model claude-3-5-sonnet-latest

# Ollama (local)
ollama serve
ollama pull qwen3:0.6b
VOYAGER_BASE_URL=http://localhost:11434/v1 ./target/release/voyager --provider ollama --model qwen3:0.6b
```

Note: `.env` files are not auto-loaded; export variables or prefix the command.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets --all-features
cargo test
cargo build --release
```
