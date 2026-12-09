//! Context management: `AGENTS.md` discovery, file tracking and compaction.

pub mod compaction;
pub mod manager;

pub use manager::ContextManager;
