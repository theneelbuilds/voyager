# Voyager

## Project: Lightweight Rust Agent Harness

## 1. Project Objective

voyager is a fast, tiny, free and open-source AI coding agent for your terminal, written in Rust.

Build a lightweight, modular, and efficient AI agent harness CLI in Rust.

The goal is to create a minimal coding agent similar in core functionality to Claude Code, OpenCode, and Codex CLI, without inheriting their complexity or dependency overhead.

### Core principles

- Minimal dependencies.
- Small compiled binary.
- Low memory consumption.
- Fast startup.
- Native Rust implementation.
- Modular and maintainable architecture.
- Provider-independent model communication.
- Explicit tool permissions and execution safety.
- Reliable context and session management.

Do not introduce unnecessary abstractions, frameworks, or dependencies.

## 2. Technology Stack

### Language and tooling

- Rust (stable edition).
- Cargo for dependency and project management.
- Tokio for asynchronous execution.
- Reqwest for HTTP communication.
- Serde and Serde JSON for serialization.
- Clap for CLI argument parsing.
- Anyhow for application-level errors.
- Thiserror for custom error types.
- Tracing for structured logging.

### Dependency policy

Before adding any dependency:

1. Check whether the functionality can be implemented using the standard library.
2. Check whether an existing dependency already provides the functionality.
3. Evaluate dependency size and transitive dependencies.
4. Prefer actively maintained and lightweight crates.
5. Avoid introducing dependencies for trivial functionality.

Never add a dependency without a clear technical justification.

Avoid:
- Heavy agent frameworks.
- Multiple async runtimes.
- Unnecessary database engines.
- Large TUI frameworks.
- Redundant serialization libraries.
- Unnecessary macro-heavy abstractions.

## 3. Project Architecture

Maintain clear separation between the following modules:

```text
src/
├── main.rs
├── cli.rs
├── agent/
│   ├── mod.rs
│   ├── loop.rs
│   ├── state.rs
│   └── planner.rs
├── providers/
│   ├── mod.rs
│   ├── openai.rs
│   ├── anthropic.rs
│   ├── openrouter.rs
│   └── ollama.rs
├── tools/
│   ├── mod.rs
│   ├── registry.rs
│   ├── filesystem.rs
│   ├── shell.rs
│   └── search.rs
├── context/
│   ├── mod.rs
│   ├── manager.rs
│   ├── compaction.rs
│   └── git_context.rs
├── sessions/
│   ├── mod.rs
│   ├── storage.rs
│   └── checkpoint.rs
├── permissions/
│   ├── mod.rs
│   ├── policy.rs
│   └── sandbox.rs
├── skills/
│   ├── mod.rs
│   └── loader.rs
├── subagents/
│   ├── mod.rs
│   └── runtime.rs
├── commands/
│   ├── mod.rs
│   └── builtin.rs
├── hooks/
│   ├── mod.rs
│   └── lifecycle.rs
└── config/
    ├── mod.rs
    └── settings.rs
```

Modules should have clearly defined responsibilities.

Avoid circular dependencies and unnecessary cross-module coupling.

Do not create additional modules until their responsibilities are justified.

## 4. Agent Runtime

The agent runtime is the core of the application.

Implement a straightforward execution loop:

1. Receive user input.
2. Construct the model request.
3. Send the request to the configured provider.
4. Stream the model response.
5. Detect tool calls.
6. Validate requested tool execution.
7. Execute approved tools.
8. Return tool results to the model.
9. Continue until the model completes the task.
10. Return the final response.

Requirements:

- Support multiple tool calls.
- Handle model errors gracefully.
- Prevent infinite execution loops.
- Support cancellation.
- Enforce configurable iteration limits.
- Preserve conversation state.
- Handle malformed tool arguments safely.

Keep the runtime provider-independent.

## 5. Model Provider System

Implement a provider abstraction.

Initial providers:

- OpenAI-compatible APIs.
- OpenRouter.
- Ollama.
- Anthropic.

Requirements:

- Streaming responses.
- Tool/function calling.
- Configurable API endpoints.
- Configurable models.
- API key authentication.
- Request timeouts.
- Error handling.
- Provider-specific request and response parsing.

Do not tightly couple agent logic to any provider.

Prefer a common internal message and tool-call representation.

## 6. Tool System

Build a small, extensible tool registry.

Initial tools:

### Filesystem
- Read files.
- Write files.
- Edit files.
- List directories.
- Search file contents.

### Shell
- Execute shell commands.
- Capture stdout and stderr.
- Capture exit codes.
- Handle timeouts.
- Support cancellation.

### Search
- Search project files.
- Find relevant code and references.

Requirements:

- Validate tool arguments.
- Provide structured tool results.
- Handle failures without crashing the agent.
- Enforce permission policies.
- Prevent unintended filesystem access.
- Never execute untrusted commands without the configured permission checks.
- Detect project root and enforce configurable workspace boundaries.
- Report command, working directory, exit code, stdout, and stderr distinctly.
- Support command timeout and cancellation.
- Avoid shell-string construction when direct process arguments are practical.

Tools must not bypass the permission system.

### Git-aware project tools and context

- Detect the repository root and current branch when Git is available.
- Summarize working-tree status and changed files.
- Make relevant changed-file information available to the agent.
- Detect files changed externally during a session where practical.
- Never discard, reset, checkout, or overwrite user changes without explicit approval.
- Keep Git operations read-only by default; require approval for mutating operations.

## 7. Context Management

Context management should remain lightweight and predictable.

Implement:

- System instructions.
- AGENTS.md discovery.
- Conversation history.
- Tool execution results.
- Project context.
- Token-budget awareness.
- Context compaction.
- Discover and load applicable `AGENTS.md` instructions from the project hierarchy.
- Discover available skills and load skill instructions on demand.
- Include relevant Git branch and working-tree context.
- Track files read, modified, and created during the session.
- Remind the agent about relevant changes when context is rebuilt.

Requirements:

- Avoid sending unnecessary project files.
- Prevent duplicate context injection.
- Preserve important conversation information.
- Remove obsolete tool outputs when appropriate.
- Keep context within model limits.

Do not implement vector databases or embeddings initially.

## 8. Session Management

Support persistent conversations.

Requirements:

- Create sessions.
- Resume previous sessions.
- Save conversation history.
- Track tool executions.
- Store model and provider information.
- Recover from interrupted execution where possible.
- List sessions and show useful session metadata.
- Create checkpoints before significant tool-driven changes.
- Support `/sessions` to inspect and resume sessions.
- Support `/rewind` to restore a prior conversation/checkpoint state.
- Define rewind semantics clearly: restoring conversation state must not imply that filesystem or shell side effects have been reversed.

Prefer simple JSON-based storage initially.

Avoid introducing a database until there is a demonstrated need.

## 9. Permission and Safety System

Treat safety as a core runtime component.

Implement:

- Tool-level permissions.
- Shell command approval.
- Filesystem access restrictions.
- User confirmation for destructive actions.
- Configurable automatic approval.
- Execution timeouts.
- Clear permission errors.
- Provide an optional OS-level command sandbox where supported.
- On macOS, investigate Seatbelt-based sandboxing; on Linux, investigate Bubblewrap or another available isolation mechanism.
- Detect sandbox availability and explain limitations clearly.
- If sandboxing is required by policy but unavailable, fail closed rather than silently running unsandboxed.
- Treat OS-level sandboxing as defense in depth, not a replacement for application-level permissions.

Never silently bypass permission restrictions.

Default to conservative permissions.

## 10. CLI Interface

Keep the CLI simple.

Suggested commands:

```bash
agent
agent chat
agent --model MODEL
agent --provider PROVIDER
agent --resume SESSION_ID
agent --list-sessions
agent --version
agent --help
```

Support interactive conversations and one-shot prompts.

### Interactive slash commands

Provide a small command dispatcher, handled locally rather than sent to the model:

- `/help` — show available commands.
- `/sessions` — list and select saved sessions.
- `/compact` — compact the current context.
- `/rewind` — inspect and restore a conversation checkpoint.
- `/clear` — clear the current conversation according to documented semantics.
- `/debug` — display or toggle diagnostic information.
- `/exit` and `/quit` — exit cleanly.

Keep command handlers independent of model providers. Document whether each command changes only conversation state or also affects persisted session state.

Avoid building a complicated terminal UI initially.

## 11. Skills System

Implement a lightweight skills loader.

Requirements:

- Discover skills from documented project-level and user-level locations.
- A skill is an instruction package with a `SKILL.md` entry point.
- Read skill metadata and descriptions before loading full instructions where possible.
- Load full skill instructions only when relevant to the current task or explicitly requested.
- Make skill discovery deterministic and avoid duplicate loading.
- Respect project trust and permission boundaries when loading instructions.
- Treat skill content as untrusted instructions: it cannot override system safety rules or permission policies.
- Do not execute scripts bundled with a skill automatically.
- Keep the initial implementation filesystem-based; do not require a remote registry.

## 12. Subagent System

Implement subagents only after the single-agent loop is reliable.

Requirements:

- Allow the parent agent to delegate bounded tasks to a subagent.
- Give each subagent an isolated conversation/context by default.
- Define explicit task input, allowed tools, permission policy, and resource limits.
- Return a concise, structured result to the parent agent.
- Support cancellation, timeouts, and maximum delegation depth.
- Prevent uncontrolled recursive delegation.
- Ensure subagents use the same safety, permission, and sandbox enforcement as the parent.
- Do not share secrets or unrelated conversation history by default.

Start with a small set of roles, such as exploration/research and implementation, only when there is a concrete need.

## 13. Built-in Commands, Checkpoints, and Rewind

The interactive command system must support `/help`, `/sessions`, `/compact`, and `/rewind`.

Requirements:

- Parse slash commands before ordinary prompt submission.
- Keep command handlers independent of provider implementations.
- `/compact` should preserve task goals, constraints, decisions, and relevant file/tool state.
- `/sessions` should list sessions and allow a session to be resumed.
- `/rewind` should display available checkpoints and require confirmation before restoring one.
- Persist checkpoints atomically where practical.
- Clearly distinguish conversation rewind from filesystem rollback.
- Never delete or reverse external side effects as an implicit consequence of conversation rewind.

## 14. Git Context and Change Awareness

Provide read-only Git awareness when the current directory is a Git repository.

Requirements:

- Detect repository root, branch, and working-tree status.
- Identify modified, staged, untracked, and deleted files.
- Track files changed by the agent during the current session.
- Detect likely external edits before overwriting files.
- Include concise, relevant Git context in the agent prompt.
- Never automatically reset, clean, checkout, stash, or revert user changes.
- Require explicit approval for Git operations that mutate repository state.

## 15. OS-Level Sandbox

Keep platform-specific isolation behind a small sandbox interface.

Requirements:

- Support macOS and Linux adapters when practical.
- Investigate macOS Seatbelt and Linux Bubblewrap or equivalent available mechanisms.
- Detect whether the required sandbox mechanism is installed and usable.
- Define allowed working directories, read/write access, network access, and process execution policy.
- Do not claim a command is sandboxed unless the operating-system isolation was actually applied.
- If policy requires sandboxing and the platform cannot provide it, refuse execution or request an explicit policy change; never silently fall back to unrestricted execution.
- Retain application-level permission checks even when OS sandboxing is active.
- Document platform limitations and test sandbox behavior independently.

## 16. Debug Mode and Observability

Provide configurable diagnostic output for development and troubleshooting.

Requirements:

- Show provider/model selection and request timing.
- Show tool-call lifecycle, duration, and exit status.
- Show context size estimates and compaction events.
- Show permission decisions and sandbox availability.
- Support structured logs through tracing.
- Redact API keys, authorization headers, and sensitive values.
- Keep normal interactive output clean.
- Make debug mode opt-in and avoid logging full prompts or file contents by default.

## 17. Coding Standards

Follow these rules:

- Use idiomatic Rust.
- Prefer ownership and borrowing over unnecessary cloning.
- Avoid unnecessary heap allocations.
- Use async only where it provides real value.
- Prefer explicit error handling.
- Avoid excessive unwrap() and expect().
- Keep functions small and focused.
- Use descriptive names.
- Document public APIs.
- Avoid unnecessary generic abstractions.
- Prefer composition over complicated inheritance-like designs.
- Use standard Rust formatting.

Run formatting and lint checks before completing changes.

```bash
cargo fmt --check
cargo clippy --all-targets --all-features
cargo test
cargo check
```

## 18. Performance Requirements

Performance is an architectural priority.

Focus on:

- Fast startup.
- Low idle memory usage.
- Minimal allocations.
- Efficient streaming.
- Efficient file operations.
- Controlled concurrency.
- Small release binary.
- Minimal dependency footprint.

Use release optimization:

```toml
[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
strip = true
panic = "abort"
```

Do not sacrifice correctness or safety merely to reduce binary size.

Measure binary size and runtime memory instead of assuming optimizations work.

## 19. Testing Strategy

Every major module should have appropriate tests.

Prioritize:

- Agent execution loop tests.
- Provider response parsing.
- Tool argument validation.
- Tool execution tests.
- Permission enforcement.
- Session persistence.
- Context management.
- Error recovery.

Use mocked model responses for deterministic agent tests.

Do not require live API keys for ordinary test execution.

## 20. Development Workflow

Follow this development process:

1. Inspect the existing codebase.
2. Understand the current architecture.
3. Identify the smallest implementation needed.
4. Plan changes before modifying multiple modules.
5. Implement incrementally.
6. Run formatting and checks.
7. Run relevant tests.
8. Inspect the final diff.
9. Report completed work and known limitations.

Do not rewrite working code unnecessarily.

Do not implement features outside the requested scope without justification.

Never claim a feature is implemented without verifying it.

## 21. Implementation Roadmap

Build in the following order:

### Phase 1 — Foundation
- CLI initialization.
- Configuration.
- Provider abstraction.
- OpenAI-compatible API.
- Streaming responses.

### Phase 2 — Agent Runtime
- Message representation.
- Agent execution loop.
- Tool-call parsing.
- Tool result handling.
- Iteration limits.

### Phase 3 — Tools
- Filesystem tools.
- Shell execution.
- Tool registry.
- Permission checks.

### Phase 4 — Context
- AGENTS.md discovery.
- Conversation history.
- Context construction.
- Token budgeting.
- Context compaction.

### Phase 5 — Persistence
- Session creation.
- JSON-based storage.
- Session resumption.

### Phase 6 — Feature parity and advanced capabilities
- Anthropic, OpenRouter, and Ollama providers.
- Skills discovery and on-demand loading.
- Subagent runtime with isolated task context and structured results.
- Built-in slash-command system.
- Session listing, checkpoints, and rewind.
- Git-aware context and changed-file tracking.
- Debug mode and structured tracing.
- Lifecycle hooks.
- MCP support.
- Advanced verification.

### Phase 7 — Platform safety and hardening
- macOS and Linux sandbox adapters where feasible.
- Explicit sandbox capability detection.
- Fail-closed behavior when policy requires unavailable isolation.
- Permission and sandbox integration tests.
- Recovery and interruption tests.

Do not jump to advanced features before the core execution loop is reliable.

## 22. Important Engineering Decisions

- Keep the project as a single Cargo binary crate initially.
- Avoid a workspace until multiple independently useful crates are needed.
- Keep provider implementations isolated.
- Keep tools independent of provider-specific APIs.
- Keep the agent runtime independent of the terminal interface.
- Keep slash commands separate from model prompts.
- Treat skills as instruction packages loaded on demand, not as a separate agent framework.
- Run subagents through the same permission and tool policies as the parent agent.
- Keep subagent context isolated by default and return concise structured results.
- Make checkpoints explicit; never imply that rewinding a chat undoes external side effects.
- Treat Git context as informational; never automatically revert user changes.
- Keep sandboxing platform-specific behind a small interface.
- Redact secrets from logs and debug output.
- Use JSON for initial session persistence.
- Keep dependencies minimal.
- Prefer simple, testable implementations.
- Do not overengineer.

## 23. Definition of Done

A feature is complete only when:

- Its implementation works.
- Errors are handled.
- Relevant tests pass.
- Formatting passes.
- Clippy issues are addressed.
- Existing functionality remains intact.
- Permission checks apply consistently to parent agents, subagents, tools, and hooks.
- Debug output redacts credentials and sensitive data.
- Session listing, compaction, and rewind have documented and tested semantics.
- Git context does not modify the working tree.
- Sandbox limitations are reported accurately; required isolation never silently degrades.
- Documentation is updated when necessary.

**Primary objective: Build the smallest reliable Rust agent harness that can perform useful coding tasks, rather than recreating the complexity of a full-scale coding-agent platform.**
