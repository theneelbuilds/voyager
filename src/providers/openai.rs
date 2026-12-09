//! OpenAI-compatible chat completions provider with server-sent-event streaming.
//!
//! The SSE framing and the chunk JSON are parsed by hand so the provider stays
//! dependency-free and the parsing can be tested without network access.

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use super::{
    BoxFuture, ChatRequest, EventStream, Message, Provider, ProviderError, Role, StreamEvent,
    ToolCall, ToolSpec,
};

/// Sentinel payload that terminates an OpenAI-compatible stream.
const DONE_SENTINEL: &str = "[DONE]";

/// Longest API error body echoed back in an error message.
const MAX_ERROR_BODY: usize = 500;

type EventSender = mpsc::UnboundedSender<Result<StreamEvent, ProviderError>>;

/// Client for APIs that implement the OpenAI chat completions protocol.
///
/// OpenAI, OpenRouter and Ollama all speak this protocol, so they share one
/// implementation. Only the identity, endpoint and whether an API key is
/// required differ.
pub struct OpenAiProvider {
    client: reqwest::Client,
    name: &'static str,
    base_url: String,
    api_key: Option<String>,
    requires_api_key: bool,
    model: String,
    idle_timeout: Duration,
}

impl OpenAiProvider {
    /// Create a provider for `base_url` (e.g. `https://api.openai.com/v1`).
    ///
    /// `timeout` bounds the connection attempt and the idle time between
    /// streamed chunks, so long generations are not cut off mid-stream.
    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::with_identity("openai", base_url, api_key, true, model, timeout)
    }

    /// OpenRouter uses the OpenAI wire format with its own endpoint and key.
    pub fn openrouter(
        base_url: impl Into<String>,
        api_key: Option<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::with_identity("openrouter", base_url, api_key, true, model, timeout)
    }

    /// Ollama exposes an OpenAI-compatible endpoint that needs no API key.
    pub fn ollama(
        base_url: impl Into<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::with_identity("ollama", base_url, None, false, model, timeout)
    }

    fn with_identity(
        name: &'static str,
        base_url: impl Into<String>,
        api_key: Option<String>,
        requires_api_key: bool,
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
            name,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key,
            requires_api_key,
            model: model.into(),
            idle_timeout: timeout,
        })
    }

    fn completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }
}

impl Provider for OpenAiProvider {
    fn name(&self) -> &'static str {
        self.name
    }

    fn chat_stream<'a>(
        &'a self,
        request: ChatRequest,
    ) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let api_key = self.api_key.as_deref().filter(|key| !key.trim().is_empty());
            if self.requires_api_key && api_key.is_none() {
                return Err(ProviderError::MissingApiKey(self.name.to_string()));
            }
            let api_key = api_key.map(str::to_string);

            tracing::debug!(
                provider = self.name(),
                model = %self.model,
                url = %self.completions_url(),
                messages = request.messages.len(),
                tools = request.tools.len(),
                "sending completion request"
            );

            let mut http_request = self
                .client
                .post(self.completions_url())
                .json(&request_body(&self.model, &request));
            if let Some(api_key) = api_key.as_deref() {
                http_request = http_request.bearer_auth(api_key);
            }

            let response = http_request.send().await.map_err(|error| {
                ProviderError::Http(scrub(&error.to_string(), api_key.as_deref()))
            })?;

            let status = response.status();
            if !status.is_success() {
                let body = response.text().await.unwrap_or_default();
                return Err(ProviderError::Api {
                    status: status.as_u16(),
                    message: scrub(&truncate(&body, MAX_ERROR_BODY), api_key.as_deref()),
                });
            }

            let (sender, stream) = mpsc::unbounded_channel();
            let idle_timeout = self.idle_timeout;
            tokio::spawn(async move {
                drive_stream(response, sender, api_key, idle_timeout).await;
            });
            Ok(stream)
        })
    }
}

/// Read the SSE body until it ends, forwarding parsed events to `sender`.
async fn drive_stream(
    mut response: reqwest::Response,
    sender: EventSender,
    api_key: Option<String>,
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
                    api_key.as_deref(),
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
    // Streams that end without `[DONE]` still complete successfully.
    let _ = sender.send(Ok(StreamEvent::Done));
}

/// Forward decoded payloads, returning `false` once the stream is finished.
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
struct ChunkResponse {
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    error: Option<ErrorBody>,
}

#[derive(Debug, Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: ChunkDelta,
}

#[derive(Debug, Default, Deserialize)]
struct ChunkDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ChunkToolCall>,
}

#[derive(Debug, Deserialize)]
struct ChunkToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<ChunkFunction>,
}

#[derive(Debug, Default, Deserialize)]
struct ChunkFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    message: String,
}

/// Build the JSON request body for a streaming completion.
fn request_body(model: &str, request: &ChatRequest) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), json!(model));
    body.insert("stream".to_string(), json!(true));
    body.insert(
        "messages".to_string(),
        serde_json::Value::Array(request.messages.iter().map(wire_message).collect()),
    );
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

fn wire_message(message: &Message) -> serde_json::Value {
    let mut wire = serde_json::Map::new();
    wire.insert(
        "role".to_string(),
        json!(match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }),
    );

    // Assistant messages that only call tools omit `content` entirely.
    if !(message.role == Role::Assistant && !message.tool_calls.is_empty()) {
        wire.insert("content".to_string(), json!(message.content));
    }
    if !message.tool_calls.is_empty() {
        wire.insert(
            "tool_calls".to_string(),
            serde_json::Value::Array(message.tool_calls.iter().map(wire_tool_call).collect()),
        );
    }
    if let Some(tool_call_id) = &message.tool_call_id {
        wire.insert("tool_call_id".to_string(), json!(tool_call_id));
    }
    serde_json::Value::Object(wire)
}

fn wire_tool_call(call: &ToolCall) -> serde_json::Value {
    json!({
        "id": call.id,
        "type": "function",
        "function": { "name": call.name, "arguments": call.arguments },
    })
}

fn wire_tool(spec: &ToolSpec) -> serde_json::Value {
    json!({
        "type": "function",
        "function": {
            "name": spec.name,
            "description": spec.description,
            "parameters": spec.parameters,
        },
    })
}

/// Interpret one SSE payload as zero or more stream events.
fn parse_payload(payload: &str) -> Result<Vec<StreamEvent>, ProviderError> {
    let payload = payload.trim();
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    if payload == DONE_SENTINEL {
        return Ok(vec![StreamEvent::Done]);
    }

    let chunk: ChunkResponse = serde_json::from_str(payload)
        .map_err(|error| ProviderError::InvalidPayload(error.to_string()))?;

    if let Some(error) = chunk.error {
        return Ok(vec![StreamEvent::Error {
            message: error.message,
        }]);
    }

    let mut events = Vec::new();
    for choice in chunk.choices {
        if let Some(content) = choice.delta.content
            && !content.is_empty()
        {
            events.push(StreamEvent::TextDelta(content));
        }
        for call in choice.delta.tool_calls {
            let function = call.function.unwrap_or_default();
            events.push(StreamEvent::ToolCallDelta {
                index: call.index,
                id: call.id,
                name: function.name,
                arguments: function.arguments,
            });
        }
    }
    Ok(events)
}

// ---------------------------------------------------------------------------
// SSE framing
// ---------------------------------------------------------------------------

/// Incremental server-sent-event decoder.
///
/// Handles `\n`, `\r\n` and `\r` line endings, ignores comment and non-`data`
/// fields, joins multi-line `data` payloads and tolerates chunks that split
/// lines or UTF-8 sequences.
#[derive(Debug, Default)]
pub(crate) struct SseDecoder {
    buffer: Vec<u8>,
    data: String,
    has_data: bool,
}

impl SseDecoder {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Feed raw bytes, returning every payload completed by this chunk.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<Result<String, ProviderError>> {
        self.buffer.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut line_start = 0;
        let mut index = 0;

        while index < self.buffer.len() {
            match self.buffer[index] {
                b'\n' => {
                    let line = self.buffer[line_start..index].to_vec();
                    self.handle_line(&line, &mut out);
                    index += 1;
                    line_start = index;
                }
                b'\r' => {
                    // Wait for the next byte to learn whether this is `\r\n`.
                    if index + 1 >= self.buffer.len() {
                        break;
                    }
                    let line = self.buffer[line_start..index].to_vec();
                    self.handle_line(&line, &mut out);
                    index += if self.buffer[index + 1] == b'\n' {
                        2
                    } else {
                        1
                    };
                    line_start = index;
                }
                _ => index += 1,
            }
        }

        if line_start > 0 {
            self.buffer.drain(..line_start);
        }
        out
    }

    /// Flush any buffered partial line and pending event at end of stream.
    pub(crate) fn finish(&mut self) -> Vec<Result<String, ProviderError>> {
        let mut out = Vec::new();
        if !self.buffer.is_empty() {
            let leftover = std::mem::take(&mut self.buffer);
            // At end of stream a trailing CR terminates the line rather than
            // starting a CRLF sequence.
            if let Some(line) = leftover.strip_suffix(b"\r") {
                self.handle_line(line, &mut out);
                self.dispatch(&mut out);
            } else {
                self.handle_line(&leftover, &mut out);
            }
        }
        self.dispatch(&mut out);
        out
    }

    fn handle_line(&mut self, line: &[u8], out: &mut Vec<Result<String, ProviderError>>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        // `:` prefixed lines are comments and carry no data.
        if line[0] == b':' {
            return;
        }

        let (field, mut value) = match line.iter().position(|byte| *byte == b':') {
            Some(position) => (&line[..position], &line[position + 1..]),
            None => (line, &line[line.len()..]),
        };
        if value.first() == Some(&b' ') {
            value = &value[1..];
        }

        if field != b"data" {
            // `event`, `id` and `retry` are not used by chat completions.
            return;
        }

        match std::str::from_utf8(value) {
            Ok(text) => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(text);
                self.has_data = true;
            }
            Err(_) => out.push(Err(ProviderError::InvalidPayload(
                "stream line is not valid UTF-8".to_string(),
            ))),
        }
    }

    fn dispatch(&mut self, out: &mut Vec<Result<String, ProviderError>>) {
        if self.has_data {
            out.push(Ok(std::mem::take(&mut self.data)));
            self.has_data = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Replace occurrences of `secret` with a placeholder.
fn scrub(text: &str, secret: Option<&str>) -> String {
    match secret.filter(|secret| !secret.is_empty()) {
        Some(secret) => text.replace(secret, "[REDACTED]"),
        None => text.to_string(),
    }
}

/// Truncate `text` to at most `limit` characters on a character boundary.
fn truncate(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((position, _)) => format!("{}…", &text[..position]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payloads(items: Vec<Result<String, ProviderError>>) -> Vec<String> {
        items
            .into_iter()
            .map(|item| item.expect("payload should decode"))
            .collect()
    }

    fn text_chunk(content: &str) -> String {
        format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{content}\"}}}}]}}\n\n")
    }

    #[test]
    fn decodes_text_deltas() {
        let mut decoder = SseDecoder::new();
        let decoded =
            payloads(decoder.feed(format!("{}{}", text_chunk("Hel"), text_chunk("lo")).as_bytes()));
        assert_eq!(decoded.len(), 2);

        let first = parse_payload(&decoded[0]).expect("valid payload");
        assert_eq!(first, vec![StreamEvent::TextDelta("Hel".to_string())]);
        let second = parse_payload(&decoded[1]).expect("valid payload");
        assert_eq!(second, vec![StreamEvent::TextDelta("lo".to_string())]);
    }

    #[test]
    fn decodes_chunks_split_mid_line() {
        let mut decoder = SseDecoder::new();
        let whole = text_chunk("split");
        let (first, second) = whole.split_at(10);

        assert!(payloads(decoder.feed(first.as_bytes())).is_empty());
        let decoded = payloads(decoder.feed(second.as_bytes()));
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            parse_payload(&decoded[0]).expect("valid payload"),
            vec![StreamEvent::TextDelta("split".to_string())]
        );
    }

    #[test]
    fn tolerates_utf8_split_across_chunks() {
        let mut decoder = SseDecoder::new();
        let whole = text_chunk("héllo");
        let split = whole.find('é').expect("contains accented char") + 1;

        assert!(payloads(decoder.feed(&whole.as_bytes()[..split])).is_empty());
        let decoded = payloads(decoder.feed(&whole.as_bytes()[split..]));
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            parse_payload(&decoded[0]).expect("valid payload"),
            vec![StreamEvent::TextDelta("héllo".to_string())]
        );
    }

    #[test]
    fn decodes_tool_call_deltas() {
        let mut decoder = SseDecoder::new();
        let stream = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.txt\\\"}\"}}]}}]}\n\n",
        );

        let decoded = payloads(decoder.feed(stream.as_bytes()));
        assert_eq!(decoded.len(), 3);

        assert_eq!(
            parse_payload(&decoded[0]).expect("valid payload"),
            vec![StreamEvent::ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("read_file".to_string()),
                arguments: Some(String::new()),
            }]
        );
        assert_eq!(
            parse_payload(&decoded[1]).expect("valid payload"),
            vec![StreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments: Some("{\"path\":".to_string()),
            }]
        );
        assert_eq!(
            parse_payload(&decoded[2]).expect("valid payload"),
            vec![StreamEvent::ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments: Some("\"a.txt\"}".to_string()),
            }]
        );
    }

    #[test]
    fn decodes_done_sentinel() {
        let mut decoder = SseDecoder::new();
        let decoded = payloads(decoder.feed(b"data: [DONE]\n\n"));
        assert_eq!(decoded, vec!["[DONE]".to_string()]);
        assert_eq!(
            parse_payload(&decoded[0]).expect("valid payload"),
            vec![StreamEvent::Done]
        );
    }

    #[test]
    fn reports_malformed_json_payload() {
        let mut decoder = SseDecoder::new();
        let decoded = payloads(decoder.feed(b"data: {not json}\n\n"));
        assert_eq!(decoded.len(), 1);

        let error = parse_payload(&decoded[0]).expect_err("payload is malformed");
        assert!(matches!(error, ProviderError::InvalidPayload(_)));
    }

    #[test]
    fn reports_invalid_utf8_line() {
        let mut decoder = SseDecoder::new();
        let items = decoder.feed(b"data: \xff\xfe\n\n");
        assert_eq!(items.len(), 1);
        assert!(items[0].is_err());
    }

    #[test]
    fn ignores_comments_and_unknown_fields() {
        let mut decoder = SseDecoder::new();
        let stream = concat!(
            ": keep-alive\n\n",
            "event: message\n",
            "id: 42\n",
            "retry: 1000\n",
            "data: [DONE]\n\n",
        );
        let decoded = payloads(decoder.feed(stream.as_bytes()));
        assert_eq!(decoded, vec!["[DONE]".to_string()]);
    }

    #[test]
    fn handles_crlf_line_endings() {
        let mut decoder = SseDecoder::new();
        assert_eq!(
            payloads(decoder.feed(b"data: first\r\n\r\n")),
            vec!["first".to_string()]
        );
    }

    #[test]
    fn handles_bare_cr_line_endings() {
        let mut decoder = SseDecoder::new();
        // The final CR may start a CRLF in the next chunk, so the event is only
        // known to be complete once the stream is flushed.
        assert!(payloads(decoder.feed(b"data: second\r\r")).is_empty());
        assert_eq!(payloads(decoder.finish()), vec!["second".to_string()]);
    }

    #[test]
    fn joins_multiline_data() {
        let mut decoder = SseDecoder::new();
        let decoded = payloads(decoder.feed(b"data: a\ndata: b\n\n"));
        assert_eq!(decoded, vec!["a\nb".to_string()]);
    }

    #[test]
    fn flushes_unterminated_event_at_end_of_stream() {
        let mut decoder = SseDecoder::new();
        assert!(payloads(decoder.feed(b"data: tail")).is_empty());
        assert_eq!(payloads(decoder.finish()), vec!["tail".to_string()]);
    }

    #[test]
    fn empty_payload_produces_no_events() {
        assert!(parse_payload("").expect("empty is valid").is_empty());
        assert!(parse_payload("   ").expect("blank is valid").is_empty());
    }

    #[test]
    fn error_object_becomes_error_event() {
        let events =
            parse_payload(r#"{"error":{"message":"rate limited"}}"#).expect("valid payload");
        assert_eq!(
            events,
            vec![StreamEvent::Error {
                message: "rate limited".to_string()
            }]
        );
    }

    fn message(role: Role, content: &str) -> Message {
        Message {
            role,
            content: content.to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    #[test]
    fn request_body_serializes_messages_and_tools() {
        let request = ChatRequest {
            messages: vec![
                message(Role::System, "be brief"),
                message(Role::User, "hi"),
                Message {
                    role: Role::Assistant,
                    content: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "call_1".to_string(),
                        name: "read_file".to_string(),
                        arguments: "{\"path\":\"a.txt\"}".to_string(),
                    }],
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: "contents".to_string(),
                    tool_calls: Vec::new(),
                    tool_call_id: Some("call_1".to_string()),
                },
            ],
            tools: vec![ToolSpec {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: json!({"type": "object"}),
            }],
            temperature: Some(0.2),
        };

        let body = request_body("test-model", &request);
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["stream"], true);
        assert_eq!(body["temperature"], json!(0.2f32));
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][2]["role"], "assistant");
        assert!(body["messages"][2].get("content").is_none());
        assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(body["messages"][3]["tool_call_id"], json!("call_1"));
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    }

    #[test]
    fn request_body_omits_unset_optional_fields() {
        let body = request_body("m", &ChatRequest::new(vec![Message::user("hi")]));
        assert!(body.get("tools").is_none());
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn scrub_removes_secret() {
        assert_eq!(
            scrub("header Bearer sk-secret rejected", Some("sk-secret")),
            "header Bearer [REDACTED] rejected"
        );
        assert_eq!(scrub("plain", None), "plain");
        assert_eq!(scrub("plain", Some("")), "plain");
    }

    #[test]
    fn truncate_keeps_char_boundaries() {
        assert_eq!(truncate("abcdef", 3), "abc…");
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("héllo", 1), "h…");
    }

    #[tokio::test]
    async fn missing_api_key_is_reported_before_networking() {
        let provider =
            OpenAiProvider::new("http://127.0.0.1:1/v1", None, "m", Duration::from_secs(1))
                .expect("client builds");
        let error = provider
            .chat_stream(ChatRequest::new(vec![Message::user("hi")]))
            .await
            .expect_err("api key is required");
        assert!(matches!(error, ProviderError::MissingApiKey(_)));
    }

    #[test]
    fn openrouter_and_ollama_keep_distinct_identities() {
        let openrouter = OpenAiProvider::openrouter(
            "https://openrouter.ai/api/v1",
            Some("sk-or".to_string()),
            "openai/gpt-4o-mini",
            Duration::from_secs(1),
        )
        .expect("client builds");
        assert_eq!(openrouter.name(), "openrouter");

        let ollama = OpenAiProvider::ollama(
            "http://localhost:11434/v1",
            "llama3.1",
            Duration::from_secs(1),
        )
        .expect("client builds");
        assert_eq!(ollama.name(), "ollama");
        assert!(!ollama.requires_api_key);
    }

    #[tokio::test]
    async fn ollama_does_not_require_an_api_key() {
        let provider = OpenAiProvider::ollama(
            "http://127.0.0.1:1/v1",
            "llama3.1",
            Duration::from_millis(200),
        )
        .expect("client builds");
        let error = provider
            .chat_stream(ChatRequest::new(vec![Message::user("hi")]))
            .await
            .expect_err("connection must fail");
        assert!(
            !matches!(error, ProviderError::MissingApiKey(_)),
            "ollama must not demand a key"
        );
    }
}
