//! Agent conversation state and cancellation.

use tokio::sync::watch;

use crate::providers::Message;

/// A token that can cancel the agent loop and any in-flight tool calls.
///
/// This is a small `CancellationToken` equivalent built on [`tokio::sync::watch`].
/// A watch channel is used rather than `Notify` because it records the
/// cancellation state, so cancelling before a waiter starts is not lost.
#[derive(Debug, Clone)]
pub struct Cancellation {
    sender: watch::Sender<bool>,
}

impl Cancellation {
    /// Create a new, uncancelled token.
    pub fn new() -> Self {
        let (sender, _) = watch::channel(false);
        Self { sender }
    }

    /// Signal cancellation. Repeated calls are harmless.
    pub fn cancel(&self) {
        self.sender.send_replace(true);
    }

    /// Wait until cancellation has been signalled. Returns immediately if it
    /// was already cancelled.
    pub async fn cancelled(&self) {
        let mut receiver = self.sender.subscribe();
        loop {
            if *receiver.borrow_and_update() {
                return;
            }
            if receiver.changed().await.is_err() {
                // The sender is gone, so no further cancellation can arrive.
                return;
            }
        }
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
    }
}

impl Default for Cancellation {
    fn default() -> Self {
        Self::new()
    }
}

/// Current conversation state shared between the loop and the CLI.
#[derive(Debug, Clone)]
pub struct Conversation {
    /// Messages in the conversation so far.
    pub messages: Vec<Message>,
    /// Maximum number of loop iterations allowed.
    pub max_iterations: u32,
    /// Iterations completed in the current run.
    pub iterations: u32,
    /// Cancellation token shared with tools.
    pub cancellation: Cancellation,
}

impl Conversation {
    /// Create a new conversation with the given system prompt and iteration limit.
    pub fn new(system_prompt: Option<String>, max_iterations: u32) -> Self {
        let mut messages = Vec::new();
        if let Some(prompt) = system_prompt.filter(|p| !p.is_empty()) {
            messages.push(Message::system(prompt));
        }
        Self {
            messages,
            max_iterations,
            iterations: 0,
            cancellation: Cancellation::new(),
        }
    }

    /// Add a message to the conversation.
    pub fn add_message(&mut self, message: Message) {
        self.messages.push(message);
    }

    /// Check if the iteration limit has been reached.
    pub fn can_continue(&self) -> bool {
        self.iterations < self.max_iterations
    }

    /// Increment the iteration counter.
    pub fn next_iteration(&mut self) {
        self.iterations += 1;
    }

    /// Reset the per-run iteration counter while keeping the conversation.
    pub fn reset_iterations(&mut self) {
        self.iterations = 0;
    }
}

impl Default for Conversation {
    fn default() -> Self {
        Self::new(None, 25)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_token_starts_uncancelled() {
        let token = Cancellation::new();
        assert!(!token.is_cancelled());
    }

    #[tokio::test]
    async fn cancellation_token_can_be_signalled() {
        let token = Cancellation::new();
        token.cancel();
        // cancelled() should return immediately after cancel()
        tokio::time::timeout(std::time::Duration::from_millis(10), token.cancelled())
            .await
            .expect("cancelled should resolve quickly");
    }

    #[test]
    fn conversation_tracks_iterations() {
        let mut conv = Conversation::new(None, 3);
        assert!(conv.can_continue());
        conv.next_iteration();
        assert!(conv.can_continue());
        conv.next_iteration();
        assert!(conv.can_continue());
        conv.next_iteration();
        assert!(!conv.can_continue());
    }

    #[test]
    fn conversation_defaults_to_25_iterations() {
        let conv = Conversation::default();
        assert_eq!(conv.max_iterations, 25);
    }

    #[test]
    fn system_prompt_is_a_system_message() {
        let conv = Conversation::new(Some("be helpful".to_string()), 3);
        assert_eq!(conv.messages.len(), 1);
        assert_eq!(conv.messages[0].role, crate::providers::Role::System);
        assert_eq!(conv.messages[0].content, "be helpful");

        let empty = Conversation::new(Some(String::new()), 3);
        assert!(empty.messages.is_empty());
    }

    #[test]
    fn resetting_iterations_keeps_messages() {
        let mut conv = Conversation::new(None, 2);
        conv.add_message(Message::user("hello"));
        conv.next_iteration();
        conv.next_iteration();
        assert!(!conv.can_continue());

        conv.reset_iterations();
        assert!(conv.can_continue());
        assert_eq!(conv.messages.len(), 1);
    }
}
