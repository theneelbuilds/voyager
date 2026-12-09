//! Agent runtime: execution loop, conversation state, and request planning.

pub mod agent_loop;
pub mod planner;
pub mod state;

use crate::config::Settings;
use crate::providers::Provider;

use self::agent_loop::TerminalUi;

/// High-level agent entry point.
pub struct Agent {
    provider: Box<dyn Provider>,
    settings: Settings,
}

impl Agent {
    /// Create a new agent with the configured provider.
    pub fn new(settings: Settings) -> Result<Self, crate::providers::ProviderError> {
        let provider = crate::providers::build(&settings)?;
        Ok(Self { provider, settings })
    }

    /// Run a one-shot prompt and return the final response.
    pub async fn run_once(&self, workspace_root: &str, prompt: &str) -> anyhow::Result<String> {
        let mut ui = TerminalUi::new();
        crate::agent::agent_loop::run_once_with_provider(
            &*self.provider,
            &self.settings,
            workspace_root,
            prompt,
            &mut ui,
        )
        .await
    }

    /// Run an interactive session (delegates to the loop module).
    pub async fn run_interactive(&self, workspace_root: &str) -> anyhow::Result<()> {
        crate::agent::agent_loop::run_interactive(&*self.provider, &self.settings, workspace_root)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_creation_uses_default_settings() {
        let agent = Agent::new(Settings::default());
        assert!(agent.is_ok());
    }
}
