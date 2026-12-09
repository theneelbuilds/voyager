//! Context management: `AGENTS.md` discovery, file tracking, Git context and compaction.

pub mod compaction;
pub mod git_context;
pub mod manager;

pub use git_context::GitContext;
pub use manager::ContextManager;
