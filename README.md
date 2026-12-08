# Voyager: Lightweight Rust Agent Harness

voyager is a fast, tiny, free and open-source AI coding agent for your terminal, written in Rust.

Build a lightweight, modular, and efficient AI agent harness CLI in Rust.

The goal is to create a minimal coding agent similar in core functionality to Claude Code, OpenCode, and Codex CLI, without inheriting their complexity or dependency overhead.

## Status

Phase 1 (foundation) is implemented: CLI, configuration, the provider
abstraction and an OpenAI-compatible streaming provider. The agent loop, tools,
sessions and the remaining providers are not implemented yet.

```bash
voyager "explain src/main.rs"   # one-shot, streams the answer
voyager chat                    # interactive session (arrives in Phase 2)
voyager --help
```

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
  "max_iterations": 25
}
```

| Variable               | Purpose                                    |
| ---------------------- | ------------------------------------------ |
| `VOYAGER_PROVIDER`     | Provider name (`openai`)                   |
| `VOYAGER_MODEL`        | Model identifier                           |
| `VOYAGER_BASE_URL`     | API base URL of the OpenAI-compatible API  |
| `VOYAGER_TIMEOUT`      | Connection and stream idle timeout, secs   |
| `VOYAGER_MAX_ITERATIONS` | Agent loop iteration cap                 |
| `VOYAGER_API_KEY`      | API key (falls back to `OPENAI_API_KEY`)   |

API keys are read from the environment only; they are never written to the
config file, printed in `--debug` output or included in error messages.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets --all-features
cargo test
cargo build --release
```
