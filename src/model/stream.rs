//! Reading OpenAI-compatible streamed chat completions.
//!
//! A streamed reply arrives as server-sent events. Each event carries a small JSON chunk: a piece
//! of text, or a piece of a tool call. [`ChatStream`] assembles them into the same
//! [`ModelResponse`] a non-streamed request returns, and hands each text piece to a listener as it
//! arrives.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::{
    gateway::ModelError,
    types::{FinishReason, ModelResponse, ModelUsage, ToolCall},
};

/// Receives each piece of reply text as it streams in.
pub(crate) type TextListener<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// Splits a byte stream into the `data:` payloads of complete server-sent events.
#[derive(Debug, Default)]
pub(crate) struct EventLines {
    pending: Vec<u8>,
}

impl EventLines {
    /// Adds bytes and returns the data of every event they complete.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line = self.pending.drain(..=end).collect::<Vec<_>>();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(data) = line.strip_prefix("data:") {
                events.push(data.trim_start().to_owned());
            }
        }
        events
    }

    /// Bytes that never ended in a line break.
    pub(crate) fn finish(self) -> Option<String> {
        let rest = String::from_utf8_lossy(&self.pending);
        rest.trim()
            .strip_prefix("data:")
            .map(|data| data.trim_start().to_owned())
    }
}

#[derive(Debug, Deserialize)]
struct Chunk {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<ChunkChoice>,
    #[serde(default)]
    usage: Option<ModelUsage>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct ChunkChoice {
    #[serde(default)]
    delta: Option<ChunkDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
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

#[derive(Debug, Deserialize)]
struct ChunkFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Default)]
struct PartialToolCall {
    id: String,
    name: String,
    arguments: String,
}

/// Assembles a streamed chat completion.
#[derive(Debug, Default)]
pub(crate) struct ChatStream {
    text: String,
    tool_calls: BTreeMap<usize, PartialToolCall>,
    finish_reason: Option<String>,
    usage: Option<ModelUsage>,
    id: Option<String>,
    model: Option<String>,
    done: bool,
}

impl ChatStream {
    /// Applies one event's data and returns the text it added, if any.
    pub(crate) fn apply(&mut self, data: &str) -> Result<Option<String>, ModelError> {
        if data == "[DONE]" {
            self.done = true;
            return Ok(None);
        }
        let chunk: Chunk = serde_json::from_str(data).map_err(ModelError::InvalidResponse)?;
        if chunk.error.is_some() {
            return Err(ModelError::StreamFailed);
        }
        self.id = self.id.take().or(chunk.id);
        self.model = self.model.take().or(chunk.model);
        if chunk.usage.is_some() {
            self.usage = chunk.usage;
        }
        let mut added = None;
        for choice in chunk.choices {
            if choice.finish_reason.is_some() {
                self.finish_reason = choice.finish_reason;
            }
            let Some(delta) = choice.delta else { continue };
            if let Some(content) = delta.content.filter(|content| !content.is_empty()) {
                self.text.push_str(&content);
                added = Some(content);
            }
            for call in delta.tool_calls {
                let partial = self.tool_calls.entry(call.index).or_default();
                if let Some(id) = call.id {
                    partial.id = id;
                }
                if let Some(function) = call.function {
                    if let Some(name) = function.name {
                        partial.name.push_str(&name);
                    }
                    if let Some(arguments) = function.arguments {
                        partial.arguments.push_str(&arguments);
                    }
                }
            }
        }
        Ok(added)
    }

    /// The bytes received so far, for the response size limit.
    pub(crate) fn size(&self) -> usize {
        self.text.len()
            + self
                .tool_calls
                .values()
                .map(|call| call.arguments.len() + call.name.len())
                .sum::<usize>()
    }

    pub(crate) fn finish(self) -> Result<ModelResponse, ModelError> {
        if !self.done && self.finish_reason.is_none() {
            return Err(ModelError::StreamFailed);
        }
        let text = Some(self.text).filter(|text| !text.trim().is_empty());
        let tool_calls = self
            .tool_calls
            .into_values()
            .map(|call| {
                let arguments = if call.arguments.trim().is_empty() {
                    serde_json::Value::Object(serde_json::Map::new())
                } else {
                    serde_json::from_str(&call.arguments)
                        .map_err(ModelError::InvalidToolArguments)?
                };
                Ok(ToolCall {
                    id: call.id,
                    name: call.name,
                    arguments,
                })
            })
            .collect::<Result<Vec<_>, ModelError>>()?;
        if text.is_none() && tool_calls.is_empty() {
            return Err(ModelError::EmptyResponse);
        }
        Ok(ModelResponse {
            text,
            tool_calls,
            finish_reason: FinishReason::from(self.finish_reason.as_deref()),
            usage: self.usage,
            provider_request_id: self.id,
            provider_model_id: self.model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_split_across_reads_are_joined() {
        let mut lines = EventLines::default();
        assert!(lines.push(b": keep-alive\n\ndata: {\"a\"").is_empty());
        assert_eq!(
            lines.push(b":1}\r\n\r\ndata: [DONE]\n"),
            ["{\"a\":1}", "[DONE]"]
        );
        assert!(lines.push(b"data: tail").is_empty());
        assert_eq!(lines.finish().as_deref(), Some("tail"));
    }

    #[test]
    fn text_deltas_assemble_into_one_reply_with_usage() {
        let mut stream = ChatStream::default();
        let first = stream
            .apply(r#"{"id":"r1","model":"m","choices":[{"delta":{"role":"assistant","content":"Hel"}}]}"#)
            .unwrap();
        assert_eq!(first.as_deref(), Some("Hel"));
        stream
            .apply(r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}]}"#)
            .unwrap();
        stream
            .apply(r#"{"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#)
            .unwrap();
        stream.apply("[DONE]").unwrap();
        let response = stream.finish().unwrap();
        assert_eq!(response.text.as_deref(), Some("Hello"));
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert_eq!(response.usage.unwrap().total_tokens, 5);
        assert_eq!(response.provider_request_id.as_deref(), Some("r1"));
    }

    #[test]
    fn split_tool_call_deltas_are_joined_by_index() {
        let mut stream = ChatStream::default();
        for data in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"list_todos","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","function":{"name":"today","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"status\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"open\"}"}}]},"finish_reason":"tool_calls"}]}"#,
        ] {
            assert_eq!(stream.apply(data).unwrap(), None);
        }
        let response = stream.finish().unwrap();
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.tool_calls.len(), 2);
        assert_eq!(response.tool_calls[0].name, "list_todos");
        assert_eq!(response.tool_calls[0].arguments["status"], "open");
        assert_eq!(response.tool_calls[1].id, "c2");
        assert_eq!(response.tool_calls[1].arguments, serde_json::json!({}));
    }

    #[test]
    fn an_error_event_or_a_cut_off_stream_fails() {
        let mut stream = ChatStream::default();
        assert!(matches!(
            stream.apply(r#"{"error":{"message":"overloaded"}}"#),
            Err(ModelError::StreamFailed)
        ));
        let mut stream = ChatStream::default();
        stream
            .apply(r#"{"choices":[{"delta":{"content":"partial"}}]}"#)
            .unwrap();
        assert!(matches!(stream.finish(), Err(ModelError::StreamFailed)));
    }
}
