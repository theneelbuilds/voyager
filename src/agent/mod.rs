//! Agent runtime: execution loop, conversation state, and request planning.

pub mod agent_loop;
pub mod planner;
pub mod state;

use crate::config::Settings;
use crate::providers::{Message, Provider};
use crate::sessions::{SessionRecorder, SessionStore};

use self::agent_loop::{TerminalUi, extract_final_text};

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

    /// Start a session, disabling persistence (with a warning) if it fails.
    fn start_session(&self, workspace_root: &str) -> Option<SessionRecorder> {
        let store = match SessionStore::from_env() {
            Ok(store) => store,
            Err(error) => {
                tracing::warn!(%error, "session persistence disabled");
                return None;
            }
        };
        match SessionRecorder::create(
            store,
            workspace_root.to_string(),
            self.provider.name().to_string(),
            self.settings.model.clone(),
        ) {
            Ok(recorder) => Some(recorder),
            Err(error) => {
                tracing::warn!(%error, "could not create session");
                None
            }
        }
    }

    /// Run a one-shot prompt and return the final response.
    pub async fn run_once(&self, workspace_root: &str, prompt: &str) -> anyhow::Result<String> {
        let mut ui = TerminalUi::new();
        let mut session = self.start_session(workspace_root);
        crate::agent::agent_loop::run_once_with_provider(
            &*self.provider,
            &self.settings,
            workspace_root,
            prompt,
            session.as_mut(),
            &mut ui,
        )
        .await
    }

    /// Run an interactive session (delegates to the loop module).
    pub async fn run_interactive(&self, workspace_root: &str) -> anyhow::Result<()> {
        let mut session = self.start_session(workspace_root);
        if let Some(recorder) = session.as_ref() {
            tracing::debug!(session = recorder.id(), "created session");
        }
        crate::agent::agent_loop::run_interactive(
            &*self.provider,
            &self.settings,
            workspace_root,
            session.as_mut(),
        )
        .await
    }

    /// Resume a saved session, optionally with one follow-up prompt.
    pub async fn resume(
        &self,
        workspace_root: &str,
        session_id: &str,
        prompt: Option<&str>,
    ) -> anyhow::Result<()> {
        let store = SessionStore::from_env()?;
        let mut session = SessionRecorder::resume(store, session_id)?;

        match prompt {
            Some(prompt) => {
                let mut messages = session.messages();
                messages.push(Message::user(prompt));
                let mut ui = TerminalUi::new();
                let result = crate::agent::agent_loop::run_agent_with_provider(
                    &*self.provider,
                    &self.settings,
                    workspace_root,
                    messages,
                    Some(&mut session),
                    &mut ui,
                )
                .await?;
                let _ = extract_final_text(&result);
                Ok(())
            }
            None => {
                crate::agent::agent_loop::run_interactive(
                    &*self.provider,
                    &self.settings,
                    workspace_root,
                    Some(&mut session),
                )
                .await
            }
        }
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
