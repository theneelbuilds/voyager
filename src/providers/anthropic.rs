//! Anthropic Messages API provider with streaming and tool use.
//!
//! Anthropic's wire format differs from OpenAI's chat completions format:
//! system instructions are a top-level string, messages carry typed content
//! blocks, and tool results are user messages. This module maps those blocks
//! onto the provider-independent types so the agent loop stays unaware of the
//! difference. SSE framing is shared with the OpenAI-compatible provider.

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use super::openai::SseDecoder;
use super::{
    BoxFuture, ChatRequest, EventStream, Message, Provider, ProviderError, Role, StreamEvent,
    ToolSpec,
};

/// Anthropic requires an explicit output cap.
const DEFAULT_MAX_TOKENS: u32 = 4096;
/// Longest API error body echoed back in an error message.
const MAX_ERROR_BODY: usize = 500;
/// Pinned API version header.
const ANTHROPIC_VERSION: &str = "2023-06-01";

type EventSender = mpsc::UnboundedSender<Result<StreamEvent, ProviderError>>;

/// Client for the Anthropic Messages API.
pub struct AnthropicProvider {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    idle_timeout: Duration,
}

impl AnthropicProvider {
    /// Create a provider for `base_url` (e.g. `https://api.anthropic.com/v1`).
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder()
            .connect_timeout(timeout)
            .build()
            .map_err(|error| {
                ProviderError::Http(format!("failed to build HTTP client: {error}"))
            })?;
        Ok(Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            model: model.into(),
            idle_timeout: timeout,
        })
    }

    fn messages_url(&self) -> String {
        format!("{}/messages", self.base_url)
    }
}

impl Provider for AnthropicProvider {
    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn chat_stream<'a>(
        &'a self,
        request: ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let api_key = self.api_key.trim();
            if api_key.is_empty() {
                return Err(ProviderError::MissingApiKey(self.name().to_string()));
            }

            tracing::debug!(
                provider = self.name(),
                model = %self.model,
                url = %self.messages_url(),
                messages = request.messages.len(),
                tools = request.tools.len(),
                "sending completion request"
            );

            let response = self
                .client
                .post(self.messages_url())
                .header("x-api-key", api_key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&request_body(&self.model, &request))
                .send()
                .await
                .map_err(|error| ProviderError::Http(scrub(&error.to_string(), api_key)))?;

            let status = response.status();
            if !status.is_success() {
                let body = response.text().await.unwrap_or_default();
                return Err(ProviderError::Api {
                    status: status.as_u16(),
                    message: scrub(&truncate(&body, MAX_ERROR_BODY), api_key),
                });
            }

            let (sender, stream) = mpsc::unbounded_channel();
            let idle_timeout = self.idle_timeout;
            let api_key = api_key.to_string();
            tokio::spawn(async move {
                drive_stream(response, sender, api_key, idle_timeout).await;
            });
            Ok(stream)
        })
    }
}

async fn drive_stream(
    mut response: reqwest::Response,
    sender: EventSender,
    api_key: String,
    idle_timeout: Duration,
) {
    let mut decoder = SseDecoder::new();

    loop {
        let chunk = match tokio::time::timeout(idle_timeout, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                let _ = sender.send(Err(ProviderError::Transport(scrub(
                    &error.to_string(),
                    &api_key,
                ))));
                return;
            }
            Err(_) => {
                let _ = sender.send(Err(ProviderError::Transport(format!(
                    "no data received from provider for {}s",
                    idle_timeout.as_secs()
                ))));
                return;
            }
        };

        if !forward(decoder.feed(&chunk), &sender) {
            return;
        }
    }

    if !forward(decoder.finish(), &sender) {
        return;
    }
    let _ = sender.send(Ok(StreamEvent::Done));
}

fn forward(items: Vec<Result<String, ProviderError>>, sender: &EventSender) -> bool {
    for item in items {
        let payload = match item {
            Ok(payload) => payload,
            Err(error) => {
                let _ = sender.send(Err(error));
                return false;
            }
        };
        match parse_payload(&payload) {
            Ok(events) => {
                for event in events {
                    let terminal = matches!(event, StreamEvent::Done | StreamEvent::Error { .. });
                    if sender.send(Ok(event)).is_err() {
                        return false;
                    }
                    if terminal {
                        return false;
                    }
                }
            }
            Err(error) => {
                let _ = sender.send(Err(error));
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Wire format
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct StreamPayload {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    index: usize,
    #[serde(default)]
    content_block: Option<ContentBlock>,
    #[serde(default)]
    delta: Option<Delta>,
    #[serde(default)]
    error: Option<ErrorBody>,
}

#[derive(Debug, Default, Deserialize)]
struct ContentBlock {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Delta {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    message: String,
}

/// Build the JSON request body for a streaming Messages API call.
fn request_body(model: &str, request: &ChatRequest) -> serde_json::Value {
    let (system, messages) = wire_messages(&request.messages);

    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), json!(model));
    body.insert("max_tokens".to_string(), json!(DEFAULT_MAX_TOKENS));
    body.insert("stream".to_string(), json!(true));
    body.insert("messages".to_string(), serde_json::Value::Array(messages));
    if !system.is_empty() {
        body.insert("system".to_string(), json!(system));
    }
    if !request.tools.is_empty() {
        body.insert(
            "tools".to_string(),
            serde_json::Value::Array(request.tools.iter().map(wire_tool).collect()),
        );
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".to_string(), json!(temperature));
    }
    serde_json::Value::Object(body)
}

/// Split system text from the conversation and convert messages to blocks.
fn wire_messages(messages: &[Message]) -> (String, Vec<serde_json::Value>) {
    let mut system_parts = Vec::new();
    let mut wire = Vec::new();
    let mut tool_results = Vec::new();

    fn flush_tool_results(wire: &mut Vec<serde_json::Value>, results: &mut Vec<serde_json::Value>) {
        if !results.is_empty() {
            wire.push(json!({ "role": "user", "content": std::mem::take(results) }));
        }
    }

    for message in messages {
        match message.role {
            Role::System => {
                flush_tool_results(&mut wire, &mut tool_results);
                if !message.content.is_empty() {
                    system_parts.push(message.content.clone());
                }
            }
            Role::User => {
                flush_tool_results(&mut wire, &mut tool_results);
                wire.push(json!({
                    "role": "user",
                    "content": [{ "type": "text", "text": message.content }],
                }));
            }
            Role::Assistant => {
                flush_tool_results(&mut wire, &mut tool_results);
                let mut blocks = Vec::new();
                if !message.content.is_empty() {
                    blocks.push(json!({ "type": "text", "text": message.content }));
                }
                for call in &message.tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": parse_input(&call.arguments),
                    }));
                }
                if !blocks.is_empty() {
                    wire.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
            Role::Tool => {
                tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
                    "content": message.content,
                }));
            }
        }
    }
    flush_tool_results(&mut wire, &mut tool_results);

    (system_parts.join("\n\n"), wire)
}

/// Tool arguments arrive as JSON text; Anthropic wants an object.
fn parse_input(arguments: &str) -> serde_json::Value {
    serde_json::from_str(arguments).unwrap_or_else(|_| json!({}))
}

fn wire_tool(spec: &ToolSpec) -> serde_json::Value {
    json!({
        "name": spec.name,
        "description": spec.description,
        "input_schema": spec.parameters,
    })
}

/// Interpret one SSE payload as zero or more stream events.
fn parse_payload(payload: &str) -> Result<Vec<StreamEvent>, ProviderError> {
    let payload = payload.trim();
    if payload.is_empty() {
        return Ok(Vec::new());
    }

    let event: StreamPayload = serde_json::from_str(payload)
        .map_err(|error| ProviderError::InvalidPayload(error.to_string()))?;

    let mut events = Vec::new();
    match event.kind.as_str() {
        "message_stop" => events.push(StreamEvent::Done),
        "error" => events.push(StreamEvent::Error {
            message: event
                .error
                .map(|error| error.message)
                .unwrap_or_else(|| "unknown provider error".to_string()),
        }),
        "content_block_start" => {
            if let Some(block) = event.content_block
                && block.kind == "tool_use"
            {
                events.push(StreamEvent::ToolCallDelta {
                    index: event.index,
                    id: block.id,
                    name: block.name,
                    arguments: Some(String::new()),
                });
            }
        }
        "content_block_delta" => {
            if let Some(delta) = event.delta {
                match delta.kind.as_str() {
                    "text_delta" => {
                        if let Some(text) = delta.text.filter(|text| !text.is_empty()) {
                            events.push(StreamEvent::TextDelta(text));
                        }
                    }
                    "input_json_delta" => {
                        if let Some(partial) = delta.partial_json {
                            events.push(StreamEvent::ToolCallDelta {
                                index: event.index,
                                id: None,
                                name: None,
                                arguments: Some(partial),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    Ok(events)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn scrub(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[REDACTED]")
    }
}

fn truncate(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((position, _)) => format!("{}…", &text[..position]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::ToolCall;

    fn text_event(text: &str) -> String {
        json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "text_delta", "text": text },
        })
        .to_string()
    }

    #[test]
    fn parses_recorded_text_deltas() {
        let events = parse_payload(&text_event("Hello")).expect("valid payload");
        assert_eq!(events, vec![StreamEvent::TextDelta("Hello".to_string())]);

        let events = parse_payload(&text_event(" world")).expect("valid payload");
        assert_eq!(events, vec![StreamEvent::TextDelta(" world".to_string())]);
    }

    #[test]
    fn parses_recorded_tool_use_start_and_input_deltas() {
        let start = json!({
            "type": "content_block_start",
            "index": 1,
            "content_block": {
                "type": "tool_use",
                "id": "toolu_01",
                "name": "read_file",
                "input": {}
            }
        })
        .to_string();
        assert_eq!(
            parse_payload(&start).expect("valid payload"),
            vec![StreamEvent::ToolCallDelta {
                index: 1,
                id: Some("toolu_01".to_string()),
                name: Some("read_file".to_string()),
                arguments: Some(String::new()),
            }]
        );

        let delta = json!({
            "type": "content_block_delta",
            "index": 1,
            "delta": { "type": "input_json_delta", "partial_json": "{\"path\":" }
        })
        .to_string();
        assert_eq!(
            parse_payload(&delta).expect("valid payload"),
            vec![StreamEvent::ToolCallDelta {
                index: 1,
                id: None,
                name: None,
                arguments: Some("{\"path\":".to_string()),
            }]
        );
    }

    #[test]
    fn parses_message_stop_and_error_events() {
        assert_eq!(
            parse_payload(r#"{"type":"message_stop"}"#).expect("valid"),
            vec![StreamEvent::Done]
        );
        assert_eq!(
            parse_payload(
                r#"{"type":"error","error":{"type":"overloaded_error","message":"overloaded"}}"#
            )
            .expect("valid"),
            vec![StreamEvent::Error {
                message: "overloaded".to_string()
            }]
        );
        assert!(
            parse_payload(r#"{"type":"ping"}"#)
                .expect("valid")
                .is_empty()
        );
    }

    #[test]
    fn rejects_malformed_payloads() {
        assert!(matches!(
            parse_payload("{not json}"),
            Err(ProviderError::InvalidPayload(_))
        ));
    }

    #[test]
    fn request_body_maps_system_messages_and_tools() {
        let request = ChatRequest {
            messages: vec![
                Message::system("be brief"),
                Message::system("prefer tests"),
                Message::user("read a.txt"),
                Message::tool_calls(
                    "",
                    vec![ToolCall {
                        id: "toolu_01".to_string(),
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"a.txt"}"#.to_string(),
                    }],
                ),
                Message::tool("toolu_01", "file contents"),
            ],
            tools: vec![ToolSpec {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: json!({"type": "object"}),
            }],
            temperature: Some(0.2),
        };

        let body = request_body("claude-test", &request);
        assert_eq!(body["model"], "claude-test");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], DEFAULT_MAX_TOKENS);
        assert_eq!(body["system"], "be brief\n\nprefer tests");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"][0]["type"], "text");
        assert_eq!(body["messages"][1]["role"], "assistant");
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][1]["content"][0]["id"], "toolu_01");
        assert_eq!(body["messages"][1]["content"][0]["input"]["path"], "a.txt");
        assert_eq!(body["messages"][2]["role"], "user");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "toolu_01");
        assert_eq!(body["tools"][0]["name"], "read_file");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    }

    #[test]
    fn consecutive_tool_results_share_one_user_message() {
        let request = ChatRequest::new(vec![
            Message::user("go"),
            Message::tool_calls(
                "",
                vec![
                    ToolCall {
                        id: "a".to_string(),
                        name: "read_file".to_string(),
                        arguments: "{}".to_string(),
                    },
                    ToolCall {
                        id: "b".to_string(),
                        name: "read_file".to_string(),
                        arguments: "{}".to_string(),
                    },
                ],
            ),
            Message::tool("a", "one"),
            Message::tool("b", "two"),
        ]);

        let body = request_body("m", &request);
        assert_eq!(body["messages"].as_array().expect("array").len(), 3);
        assert_eq!(
            body["messages"][2]["content"]
                .as_array()
                .expect("blocks")
                .len(),
            2
        );
    }

    #[test]
    fn malformed_tool_arguments_become_an_empty_object() {
        let request = ChatRequest::new(vec![Message::tool_calls(
            "",
            vec![ToolCall {
                id: "a".to_string(),
                name: "read_file".to_string(),
                arguments: "{not json}".to_string(),
            }],
        )]);
        let body = request_body("m", &request);
        assert_eq!(body["messages"][0]["content"][0]["input"], json!({}));
    }
}
