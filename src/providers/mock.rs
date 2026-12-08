//! Deterministic provider used by tests; never performs network I/O.

use tokio::sync::mpsc;

use super::{BoxFuture, ChatRequest, EventStream, Provider, ProviderError, StreamEvent};

/// A provider that replays a fixed script of events.
pub struct MockProvider {
    scripted: Vec<StreamEvent>,
}

impl MockProvider {
    /// Replay exactly `scripted`, in order.
    pub fn new(scripted: Vec<StreamEvent>) -> Self {
        Self { scripted }
    }

    /// Replay `text` as a single text delta followed by [`StreamEvent::Done`].
    pub fn text(text: impl Into<String>) -> Self {
        Self::new(vec![StreamEvent::TextDelta(text.into()), StreamEvent::Done])
    }
}

impl Provider for MockProvider {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn chat_stream<'a>(
        &'a self,
        _request: ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let (sender, receiver) = mpsc::unbounded_channel();
            for event in &self.scripted {
                let _ = sender.send(Ok(event.clone()));
            }
            Ok(receiver)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn text_helper_streams_text_then_done() {
        let mut events = MockProvider::text("hi")
            .chat_stream(ChatRequest::default())
            .await
            .expect("stream starts");

        assert_eq!(
            events.recv().await.transpose().expect("event ok"),
            Some(StreamEvent::TextDelta("hi".to_string()))
        );
        assert_eq!(
            events.recv().await.transpose().expect("event ok"),
            Some(StreamEvent::Done)
        );
        assert!(events.recv().await.is_none());
    }
}
