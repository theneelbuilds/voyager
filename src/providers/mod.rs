//! Provider-independent model communication.
//!
//! The common types in this module are the only representation the rest of the
//! harness knows about; provider-specific wire formats live in submodules.

use std::future::Future;
use std::pin::Pin;

use tokio::sync::mpsc;

use crate::config::Settings;

pub mod anthropic;
pub mod openai;

#[cfg(test)]
pub mod mock;

/// Default OpenRouter endpoint.
const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
/// Default local Ollama endpoint (OpenAI-compatible).
const OLLAMA_BASE_URL: &str = "http://localhost:11434/v1";
/// Default Anthropic endpoint.
const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com/v1";

/// Boxed future used by the provider trait so it stays object safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Stream of model events produced by a provider.
pub type EventStream = mpsc::UnboundedReceiver<Result<StreamEvent, ProviderError>>;

/// Author of a [`Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// System instructions.
    System,
    /// End-user input.
    User,
    /// Model output.
    Assistant,
    /// Result of a tool call.
    Tool,
}

/// One entry in the conversation sent to a model.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Message {
    /// Who produced the message.
    pub role: Role,
    /// Text content; empty for assistant messages that only call tools.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    /// Tool calls requested by an assistant message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Identifier of the tool call this message answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    fn plain(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// A system instruction message.
    pub fn system(content: impl Into<String>) -> Self {
        Self::plain(Role::System, content)
    }

    /// A user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self::plain(Role::User, content)
    }

    /// An assistant message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::plain(Role::Assistant, content)
    }

    /// A tool result answering `tool_call_id`.
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }

    /// An assistant message that requests `tool_calls`.
    pub fn tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
        }
    }
}

/// A tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    /// Provider-assigned identifier used to match the tool result.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Raw JSON arguments, kept as text because they arrive incrementally.
    pub arguments: String,
}

/// Description of a tool offered to the model.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ToolSpec {
    /// Tool name.
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// JSON Schema describing the arguments.
    pub parameters: serde_json::Value,
}

/// Incremental output of a streaming completion.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// Text appended to the assistant message.
    TextDelta(String),
    /// Fragment of a tool call, matched by `index`.
    ToolCallDelta {
        /// Position of the call within the response.
        index: usize,
        /// Identifier, usually only present on the first fragment.
        id: Option<String>,
        /// Tool name, usually only present on the first fragment.
        name: Option<String>,
        /// Fragment of the JSON arguments string.
        arguments: Option<String>,
    },
    /// The stream completed successfully.
    Done,
    /// The provider reported an error mid-stream.
    Error {
        /// Human-readable error, already redacted.
        message: String,
    },
}

/// A single model request.
#[derive(Debug, Clone, Default)]
pub struct ChatRequest {
    /// Conversation so far.
    pub messages: Vec<Message>,
    /// Tools the model may call.
    pub tools: Vec<ToolSpec>,
    /// Optional sampling temperature.
    pub temperature: Option<f32>,
}

impl ChatRequest {
    /// A request with no tools and provider-default sampling.
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages,
            ..Self::default()
        }
    }
}

/// Errors a provider can produce.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum ProviderError {
    /// The provider requires an API key that is not configured.
    #[error("missing API key for provider {0}; set VOYAGER_API_KEY or OPENAI_API_KEY")]
    MissingApiKey(String),
    /// The HTTP request failed before a response was available.
    #[error("request to provider failed: {0}")]
    Http(String),
    /// The provider returned a non-success status.
    #[error("provider returned HTTP {status}: {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// Response body or status text.
        message: String,
    },
    /// The response body could not be read.
    #[error("stream transport error: {0}")]
    Transport(String),
    /// A streamed payload could not be interpreted.
    #[error("invalid stream payload: {0}")]
    InvalidPayload(String),
    /// The configured provider is not implemented.
    #[error(
        "unsupported provider {0:?}; supported providers: openai, openrouter, anthropic, ollama"
    )]
    UnsupportedProvider(String),
}

/// Model backend used by the agent runtime.
///
/// Implementations translate between the common types in this module and a
/// provider-specific wire format. Nothing outside `providers` should know
/// which backend is in use.
pub trait Provider: Send + Sync {
    /// Short provider identifier, e.g. `openai`.
    fn name(&self) -> &'static str;

    /// Start a streaming completion.
    fn chat_stream<'a>(
        &'a self,
        request: ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>>;
}

/// Build the provider selected by `settings`.
pub fn build(settings: &Settings) -> Result<Box<dyn Provider>, ProviderError> {
    let timeout = settings.timeout_duration();
    // A provider-specific default endpoint is used unless the configured base
    // URL was explicitly changed from the built-in OpenAI default.
    let base_url = |fallback: &'static str| {
        if settings.base_url == crate::config::DEFAULT_BASE_URL {
            fallback.to_string()
        } else {
            settings.base_url.clone()
        }
    };

    match settings.provider.as_str() {
        "openai" | "openai-compatible" => Ok(Box::new(openai::OpenAiProvider::new(
            settings.base_url.clone(),
            settings.api_key.clone(),
            settings.model.clone(),
            timeout,
        )?)),
        "openrouter" => Ok(Box::new(openai::OpenAiProvider::openrouter(
            base_url(OPENROUTER_BASE_URL),
            settings.api_key.clone(),
            settings.model.clone(),
            timeout,
        )?)),
        "ollama" => Ok(Box::new(openai::OpenAiProvider::ollama(
            base_url(OLLAMA_BASE_URL),
            settings.model.clone(),
            timeout,
        )?)),
        "anthropic" => Ok(Box::new(anthropic::AnthropicProvider::new(
            base_url(ANTHROPIC_BASE_URL),
            settings.api_key.clone().unwrap_or_default(),
            settings.model.clone(),
            timeout,
        )?)),
        other => Err(ProviderError::UnsupportedProvider(other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mock_provider_streams_scripted_events() {
        let provider = mock::MockProvider::new(vec![
            StreamEvent::TextDelta("hello".to_string()),
            StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                arguments: Some("{\"path\":".to_string()),
            },
            StreamEvent::Done,
        ]);

        let mut stream = provider
            .chat_stream(ChatRequest::new(vec![Message::user("hi")]))
            .await
            .expect("stream starts");

        assert_eq!(
            stream.recv().await.transpose().expect("event ok"),
            Some(StreamEvent::TextDelta("hello".to_string()))
        );
        assert_eq!(
            stream.recv().await.transpose().expect("event ok"),
            Some(StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                arguments: Some("{\"path\":".to_string()),
            })
        );
        assert_eq!(
            stream.recv().await.transpose().expect("event ok"),
            Some(StreamEvent::Done)
        );
        assert!(stream.recv().await.is_none());
    }

    #[test]
    fn messages_serialize_with_omitted_empty_fields() {
        let message = Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: "call_1".to_string(),
                name: "read".to_string(),
                arguments: "{}".to_string(),
            }],
            tool_call_id: None,
        };
        let value = serde_json::to_value(&message).expect("serializes");
        assert_eq!(value["role"], "assistant");
        assert!(value.get("content").is_none());
        assert!(value.get("tool_call_id").is_none());
        assert_eq!(value["tool_calls"][0]["name"], "read");
    }

    #[test]
    fn build_rejects_unknown_provider() {
        let settings = Settings {
            provider: "nope".to_string(),
            ..Settings::default()
        };
        assert!(matches!(
            build(&settings),
            Err(ProviderError::UnsupportedProvider(_))
        ));
    }

    #[test]
    fn build_creates_openai_provider() {
        let settings = Settings::default();
        let provider = build(&settings).expect("builds");
        assert_eq!(provider.name(), "openai");
    }

    #[test]
    fn build_creates_openrouter_ollama_and_anthropic_providers() {
        let mut settings = Settings {
            provider: "openrouter".to_string(),
            api_key: Some("sk-or".to_string()),
            ..Settings::default()
        };
        assert_eq!(build(&settings).expect("builds").name(), "openrouter");

        settings.provider = "ollama".to_string();
        settings.api_key = None;
        assert_eq!(build(&settings).expect("builds").name(), "ollama");

        settings.provider = "anthropic".to_string();
        settings.api_key = Some("sk-ant".to_string());
        assert_eq!(build(&settings).expect("builds").name(), "anthropic");
    }

    #[test]
    fn unsupported_provider_error_lists_the_supported_set() {
        let settings = Settings {
            provider: "nope".to_string(),
            ..Settings::default()
        };
        let message = match build(&settings) {
            Ok(_) => panic!("provider must be rejected"),
            Err(error) => error.to_string(),
        };
        for name in ["openai", "openrouter", "anthropic", "ollama"] {
            assert!(message.contains(name), "{message}");
        }
    }
}
