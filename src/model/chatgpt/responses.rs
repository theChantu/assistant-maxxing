use super::{RESOURCE, http, token};
use crate::{
    identity::UserId,
    model::{
        ModelProvider,
        discovery::Candidate,
        gateway::ModelError,
        stream::{EventLines, TextListener},
        types::*,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) async fn models(
    provider: &ModelProvider,
    user: UserId,
) -> super::Result<Vec<Candidate>> {
    #[derive(Deserialize)]
    struct Catalog {
        models: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        slug: String,
        display_name: Option<String>,
        visibility: String,
        context_window: Option<u32>,
        max_output_tokens: Option<u32>,
    }
    let response = http()?
        .get(format!("{RESOURCE}/models"))
        .bearer_auth(token(provider, user).await?)
        .send()
        .await
        .map_err(|_| "Cannot reach the ChatGPT model catalog.")?;
    let catalog:Catalog=response.error_for_status().map_err(|_|"ChatGPT rejected the model catalog request. Check your connection with /setup chatgpt.")?.json().await.map_err(|_|"Invalid ChatGPT model catalog.")?;
    Ok(catalog
        .models
        .into_iter()
        .filter(|e| e.visibility == "list" && !e.slug.is_empty())
        .map(|e| Candidate {
            id: e.slug,
            name: e.display_name,
            context: Some(e.context_window.unwrap_or(16384)),
            output: Some(e.max_output_tokens.unwrap_or(2048)),
            capabilities: Some("text,tools".into()),
        })
        .collect())
}

fn payload(model: &str, request: &ModelRequest) -> Result<Value, ModelError> {
    let mut input = Vec::new();
    for message in &request.messages {
        let role = match message.role {
            MessageRole::System => "developer",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        };
        if role == "tool" {
            let [ContentPart::Text(result)] = message.content.as_slice() else {
                return Err(ModelError::ChatGpt("Invalid tool result."));
            };
            input.push(json!({"type":"function_call_output","call_id":message.tool_call_id,"output":result}));
            continue;
        }
        if !message.content.is_empty() {
            let content=message.content.iter().map(|part|match part{
                ContentPart::Text(s)=>json!({"type":if role=="assistant"{"output_text"}else{"input_text"},"text":s}),
                ContentPart::Image(img)=>json!({"type":"input_image","image_url":format!("data:{};base64,{}",img.media_type,STANDARD.encode(&img.data))}),
            }).collect::<Vec<_>>();
            input.push(json!({"role":role,"content":content}));
        }
        for call in &message.tool_calls {
            input.push(json!({"type":"function_call","namespace":"assistant_tools","name":call.name,"call_id":call.id,"arguments":call.arguments.to_string()}));
        }
    }
    let mut body = json!({"model":model,"input":input,"stream":true,"store":false});
    if let Some(key) = &request.cache_key {
        body["prompt_cache_key"] = key.as_str().into();
    }
    if !request.tools.is_empty() {
        let tools=request.tools.iter().map(|t|json!({"type":"function","name":t.name,"description":t.description,"parameters":t.parameters,"strict":false})).collect::<Vec<_>>();
        body["tools"] = json!([{"type":"namespace","name":"assistant_tools","description":"Tools executed by the local assistant under its approval policy.","tools":tools}]);
        body["parallel_tool_calls"] = false.into();
    }
    if let Some(format) = &request.structured_output {
        body["text"] = json!({"format":{"type":"json_schema","name":format.name,"schema":format.schema,"strict":format.strict}});
    }
    Ok(body)
}

pub(crate) async fn complete(
    provider: &ModelProvider,
    user: UserId,
    model: &str,
    request: &ModelRequest,
    on_text: Option<TextListener<'_>>,
) -> Result<ModelResponse, ModelError> {
    let access = token(provider, user).await.map_err(ModelError::ChatGpt)?;
    let mut response = http()
        .map_err(ModelError::ChatGpt)?
        .post(format!("{RESOURCE}/responses"))
        .timeout(std::time::Duration::from_secs(120))
        .bearer_auth(access)
        .json(&payload(model, request)?)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        // Admission errors are small JSON bodies; read a bounded prefix only to find the code.
        let mut body = Vec::new();
        while let Ok(Some(chunk)) = response.chunk().await {
            body.extend_from_slice(&chunk);
            if body.len() > 64 * 1024 {
                break;
            }
        }
        let code = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|value| error_code(&value).map(str::to_owned));
        if status == reqwest::StatusCode::UNAUTHORIZED {
            super::forget_access(provider, user).await;
        }
        return Err(match code.as_deref().and_then(plan_error) {
            Some(message) => ModelError::ChatGpt(message),
            None if status == reqwest::StatusCode::UNAUTHORIZED => ModelError::ChatGpt(REAUTHORIZE),
            None => ModelError::Api {
                status,
                retry_after: None,
            },
        });
    }
    let mut lines = EventLines::default();
    let mut received = 0usize;
    while let Some(chunk) = response.chunk().await? {
        received += chunk.len();
        if received > 8 * 1024 * 1024 {
            return Err(ModelError::ResponseTooLarge);
        }
        for data in lines.push(&chunk) {
            if let Some(response) = read_event(&data, on_text)? {
                return Ok(response);
            }
        }
    }
    if let Some(data) = lines.finish()
        && let Some(response) = read_event(&data, on_text)?
    {
        return Ok(response);
    }
    Err(DISCONNECTED)
}

const DISCONNECTED: ModelError =
    ModelError::ChatGpt("ChatGPT disconnected before completing the response.");

/// Reads one event's data. Text deltas go to the listener; the completed event ends the reply.
fn read_event(
    data: &str,
    on_text: Option<TextListener<'_>>,
) -> Result<Option<ModelResponse>, ModelError> {
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(data).map_err(ModelError::InvalidResponse)?;
    match value["type"].as_str() {
        Some("response.output_text.delta") => {
            if let (Some(on_text), Some(delta)) = (on_text, value["delta"].as_str())
                && !delta.is_empty()
            {
                on_text(delta);
            }
            Ok(None)
        }
        Some("response.completed") => decode_response(&value["response"]).map(Some),
        Some("response.failed" | "response.incomplete" | "error") => Err(ModelError::ChatGpt(
            error_code(&value).and_then(plan_error).unwrap_or(
                "ChatGPT could not complete the response. Check your plan usage and retry.",
            ),
        )),
        _ => Ok(None),
    }
}

#[cfg(test)]
fn read_events(stream: &str) -> Result<ModelResponse, ModelError> {
    let mut lines = EventLines::default();
    for data in lines.push(stream.as_bytes()) {
        if let Some(response) = read_event(&data, None)? {
            return Ok(response);
        }
    }
    Err(DISCONNECTED)
}
const REAUTHORIZE: &str =
    "ChatGPT no longer authorizes this app. Run /setup chatgpt in the terminal to sign in again.";

/// Finds an error code in an HTTP error body or a failed stream event.
fn error_code(value: &Value) -> Option<&str> {
    [
        &value["error"]["code"],
        &value["response"]["error"]["code"],
        &value["code"],
    ]
    .into_iter()
    .find_map(Value::as_str)
}

/// Maps OpenAI's documented plan-usage error codes to actionable messages.
fn plan_error(code: &str) -> Option<&'static str> {
    Some(match code {
        "subscription_sharing_usage_limit_exceeded" => {
            "Your ChatGPT plan usage limit for this app has been reached. Check https://chatgpt.com/settings/usage or choose another model with /model."
        }
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => {
            "ChatGPT plan usage is temporarily unavailable. Please try again shortly."
        }
        "subscription_sharing_user_not_eligible" => {
            "This ChatGPT account's plan does not include usage in other apps. Choose another model with /model."
        }
        "subscription_sharing_unsupported_capability"
        | "subscription_sharing_route_not_supported" => {
            "ChatGPT plan usage does not support a feature this request needed. Choose another model with /model."
        }
        "subscription_sharing_invalid_user"
        | "chatpass_v2_scope_not_authorized"
        | "chatpass_v2_invalid_authorization_context" => REAUTHORIZE,
        _ => return None,
    })
}

fn decode_response(value: &Value) -> Result<ModelResponse, ModelError> {
    let mut text = String::new();
    let mut calls = Vec::new();
    for item in value["output"]
        .as_array()
        .ok_or(ModelError::MissingChoice)?
    {
        match item["type"].as_str() {
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    if let Some(s) = part["text"].as_str().or(part["refusal"].as_str()) {
                        text.push_str(s);
                    }
                }
            }
            Some("function_call") => {
                if item["namespace"]
                    .as_str()
                    .is_some_and(|ns| ns != "assistant_tools")
                {
                    return Err(ModelError::ChatGpt("Unexpected ChatGPT tool namespace."));
                }
                calls.push(ToolCall {
                    id: item["call_id"]
                        .as_str()
                        .ok_or(ModelError::MissingChoice)?
                        .into(),
                    name: item["name"]
                        .as_str()
                        .ok_or(ModelError::MissingChoice)?
                        .into(),
                    arguments: serde_json::from_str(
                        item["arguments"]
                            .as_str()
                            .ok_or(ModelError::MissingChoice)?,
                    )
                    .map_err(ModelError::InvalidToolArguments)?,
                });
            }
            _ => {}
        }
    }
    if text.is_empty() && calls.is_empty() {
        return Err(ModelError::EmptyResponse);
    }
    let usage = &value["usage"];
    Ok(ModelResponse {
        text: (!text.is_empty()).then_some(text),
        finish_reason: if calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        },
        tool_calls: calls,
        usage: usage["total_tokens"].as_u64().map(|total| ModelUsage {
            prompt_tokens: usage["input_tokens"].as_u64().unwrap_or(0),
            completion_tokens: usage["output_tokens"].as_u64().unwrap_or(0),
            total_tokens: total,
            cost: None,
            cached_prompt_tokens: usage["input_tokens_details"]["cached_tokens"].as_u64(),
        }),
        provider_request_id: value["id"].as_str().map(str::to_owned),
        provider_model_id: value["model"].as_str().map(str::to_owned),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_completed_stream_and_returns_proposal() {
        assert!(read_events("data: {\"type\":\"response.output_text.delta\"}\n\n").is_err());
        let event = json!({"type":"response.completed","response":{"output":[{"type":"function_call","namespace":"assistant_tools","name":"rename_project","call_id":"one","arguments":"{\"project\":\"Moving\"}"}]}});
        let reply = read_events(&format!(
            "event: response.completed\r\ndata: {event}\r\n\r\n"
        ))
        .unwrap();
        assert_eq!(reply.tool_calls[0].arguments["project"], "Moving");
        assert_eq!(reply.finish_reason, FinishReason::ToolCalls);
    }
    #[test]
    fn text_deltas_reach_the_listener_before_the_completed_reply() {
        let received = std::sync::Mutex::new(String::new());
        let listener = |text: &str| received.lock().unwrap().push_str(text);
        for delta in ["Hel", "lo"] {
            let data = json!({"type":"response.output_text.delta","delta":delta}).to_string();
            assert!(read_event(&data, Some(&listener)).unwrap().is_none());
        }
        assert_eq!(received.lock().unwrap().as_str(), "Hello");
        let done = json!({"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"Hello"}]}]}});
        let reply = read_event(&done.to_string(), Some(&listener))
            .unwrap()
            .unwrap();
        assert_eq!(reply.text.as_deref(), Some("Hello"));
    }

    #[test]
    fn plan_errors_explain_limits_and_reauthorization() {
        let limit = json!({"error":{"code":"subscription_sharing_usage_limit_exceeded"}});
        assert!(
            error_code(&limit)
                .and_then(plan_error)
                .unwrap()
                .contains("usage limit")
        );
        let failed = format!(
            "data: {}\n\n",
            json!({"type":"response.failed","response":{"error":{"code":"chatpass_v2_scope_not_authorized"}}})
        );
        assert!(matches!(
            read_events(&failed),
            Err(ModelError::ChatGpt(REAUTHORIZE))
        ));
        assert_eq!(plan_error("rate_limit_exceeded"), None);
        assert_eq!(error_code(&json!({"detail":"denied"})), None);
    }

    #[test]
    fn plan_request_uses_developer_and_does_not_send_unsupported_options() {
        let mut request = ModelRequest::text(vec![
            ModelMessage::text(MessageRole::System, "guide"),
            ModelMessage::tool("one", "ok"),
        ]);
        request.max_output_tokens = Some(10);
        let body = payload("test", &request).unwrap();
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["input"][1]["call_id"], "one");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert!(body.get("max_output_tokens").is_none());
        assert!(body.get("prompt_cache_key").is_none());

        request.cache_key = Some("opaque".into());
        let body = payload("test", &request).unwrap();
        assert_eq!(body["prompt_cache_key"], "opaque");
    }
}
