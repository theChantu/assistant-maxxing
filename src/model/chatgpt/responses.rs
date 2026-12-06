use super::{RESOURCE, http, token};
use crate::{
    identity::UserId,
    model::{ModelProvider, discovery::Candidate, gateway::ModelError, types::*},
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
    if !response.status().is_success() {
        return Err(ModelError::Api {
            status: response.status(),
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
            return Err(ModelError::ResponseTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    let stream = std::str::from_utf8(&bytes)
        .map_err(|_| ModelError::ChatGpt("Invalid ChatGPT response stream."))?;
    read_events(stream)
}

fn read_events(stream: &str) -> Result<ModelResponse, ModelError> {
    let normalized = stream.replace("\r\n", "\n");
    for event in normalized.split("\n\n") {
        let data = event
            .lines()
            .filter_map(|s| s.strip_prefix("data:"))
            .collect::<Vec<_>>()
            .join("\n");
        if data.trim().is_empty() || data.trim() == "[DONE]" {
            continue;
        }
        let value: Value = serde_json::from_str(&data).map_err(ModelError::InvalidResponse)?;
        match value["type"].as_str() {
            Some("response.completed") => return decode_response(&value["response"]),
            Some("response.failed" | "response.incomplete" | "error") => {
                return Err(ModelError::ChatGpt(
                    "ChatGPT could not complete the response. Check your plan usage and retry.",
                ));
            }
            _ => {}
        }
    }
    Err(ModelError::ChatGpt(
        "ChatGPT disconnected before completing the response.",
    ))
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
    }
}
