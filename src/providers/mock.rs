//! Deterministic provider used by tests; never performs network I/O.

use std::collections::VecDeque;
use std::sync::Mutex;

use tokio::sync::mpsc;

use super::{BoxFuture, ChatRequest, EventStream, Provider, ProviderError, StreamEvent};

/// A provider that replays a fixed script of events.
///
/// Each call to [`Provider::chat_stream`] consumes one scripted *turn*, so a
/// multi-iteration agent run can be tested deterministically.
pub struct MockProvider {
    turns: Mutex<VecDeque<Vec<StreamEvent>>>,
}

impl MockProvider {
    /// Replay exactly `scripted` for the first (and only) completion.
    pub fn new(scripted: Vec<StreamEvent>) -> Self {
        Self::turns(vec![scripted])
    }

    /// Provide one script per completion request.
    pub fn turns(turns: Vec<Vec<StreamEvent>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
        }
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
            let events = self
                .turns
                .lock()
                .expect("mock provider lock poisoned")
                .pop_front()
                .unwrap_or_default();
            let (sender, receiver) = mpsc::unbounded_channel();
            for event in events {
                let _ = sender.send(Ok(event));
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

    #[tokio::test]
    async fn turns_are_consumed_in_order() {
        let provider = MockProvider::turns(vec![
            vec![StreamEvent::TextDelta("first".to_string())],
            vec![StreamEvent::TextDelta("second".to_string())],
        ]);

        let mut first = provider
            .chat_stream(ChatRequest::default())
            .await
            .expect("first stream");
        assert_eq!(
            first.recv().await.transpose().expect("event ok"),
            Some(StreamEvent::TextDelta("first".to_string()))
        );

        let mut second = provider
            .chat_stream(ChatRequest::default())
            .await
            .expect("second stream");
        assert_eq!(
            second.recv().await.transpose().expect("event ok"),
            Some(StreamEvent::TextDelta("second".to_string()))
        );

        let mut exhausted = provider
            .chat_stream(ChatRequest::default())
            .await
            .expect("empty stream");
        assert!(exhausted.recv().await.is_none());
    }
}
