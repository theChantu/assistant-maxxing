use super::{ContextMessage, ConversationError, ConversationRole};
use crate::model::types::ToolDefinition;

const MAX_HISTORY_MESSAGES: usize = 40;
const MAX_REQUESTED_OUTPUT_TOKENS: u32 = 2_048;
const SAFETY_MARGIN_TOKENS: u32 = 256;
const MESSAGE_OVERHEAD_TOKENS: u32 = 8;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContextPlan {
    pub(crate) messages: Vec<ContextMessage>,
    pub(crate) estimated_input_tokens: u32,
    pub(crate) requested_output_tokens: u32,
}

pub(crate) fn build_context(
    system_prompt: &str,
    messages: &[ContextMessage],
    tools: &[ToolDefinition],
    context_window: u32,
    model_max_output_tokens: u32,
) -> Result<ContextPlan, ConversationError> {
    let current_start = messages
        .iter()
        .rposition(|message| message.role == ConversationRole::User)
        .ok_or(ConversationError::InputTooLarge)?;
    let (prior, current) = messages.split_at(current_start);
    if current
        .first()
        .is_none_or(|message| message.role != ConversationRole::User)
    {
        return Err(ConversationError::InvalidStoredValue(
            "current message role",
        ));
    }

    let requested_output_tokens = output_limit(model_max_output_tokens);
    let input_budget = context_window
        .checked_sub(requested_output_tokens)
        .and_then(|value| value.checked_sub(SAFETY_MARGIN_TOKENS))
        .ok_or(ConversationError::InputTooLarge)?;
    let fixed_tokens = estimate_text(system_prompt)
        .saturating_add(MESSAGE_OVERHEAD_TOKENS)
        .saturating_add(estimate_tools(tools))
        .saturating_add(
            current
                .iter()
                .map(estimate_message)
                .fold(0_u32, u32::saturating_add),
        );
    if fixed_tokens > input_budget {
        return Err(ConversationError::InputTooLarge);
    }

    let candidates = bounded_prior(prior);
    let units = conversation_units(&candidates);
    let mut selected_units = Vec::new();
    let mut estimated_input_tokens = fixed_tokens;
    for unit in units.iter().rev() {
        let unit_tokens = unit
            .iter()
            .map(estimate_message)
            .fold(0_u32, u32::saturating_add);
        if estimated_input_tokens.saturating_add(unit_tokens) > input_budget {
            break;
        }
        estimated_input_tokens += unit_tokens;
        selected_units.push(unit);
    }

    let mut selected = selected_units
        .into_iter()
        .rev()
        .flat_map(|unit| unit.iter().cloned())
        .collect::<Vec<_>>();
    selected.extend_from_slice(current);

    Ok(ContextPlan {
        messages: selected,
        estimated_input_tokens,
        requested_output_tokens,
    })
}

fn bounded_prior(messages: &[ContextMessage]) -> Vec<ContextMessage> {
    let start = messages.len().saturating_sub(MAX_HISTORY_MESSAGES);
    let mut bounded = messages[start..].to_vec();
    while bounded
        .first()
        .is_some_and(|message| message.role != ConversationRole::User)
    {
        bounded.remove(0);
    }
    bounded
}

fn conversation_units(messages: &[ContextMessage]) -> Vec<Vec<ContextMessage>> {
    let mut units: Vec<Vec<ContextMessage>> = Vec::new();
    for message in messages {
        if message.role != ConversationRole::User && !units.is_empty() {
            units
                .last_mut()
                .expect("unit should exist")
                .push(message.clone());
        } else {
            units.push(vec![message.clone()]);
        }
    }
    units
}

fn estimate_message(message: &ContextMessage) -> u32 {
    let content = message.content.as_deref().map(estimate_text).unwrap_or(0);
    let calls = message.tool_calls.iter().fold(0_u32, |total, call| {
        total
            .saturating_add(estimate_text(&call.id))
            .saturating_add(estimate_text(&call.name))
            .saturating_add(estimate_text(&call.arguments.to_string()))
    });
    content
        .saturating_add(calls)
        .saturating_add(
            message
                .tool_call_id
                .as_deref()
                .map(estimate_text)
                .unwrap_or(0),
        )
        .saturating_add(MESSAGE_OVERHEAD_TOKENS)
}

pub(crate) fn estimate_fixed_input(system_prompt: &str, current: &ContextMessage) -> u32 {
    estimate_text(system_prompt)
        .saturating_add(MESSAGE_OVERHEAD_TOKENS)
        .saturating_add(estimate_message(current))
}

pub(crate) const fn output_limit(model_max_output_tokens: u32) -> u32 {
    if model_max_output_tokens < MAX_REQUESTED_OUTPUT_TOKENS {
        model_max_output_tokens
    } else {
        MAX_REQUESTED_OUTPUT_TOKENS
    }
}

pub(crate) fn estimate_tools(tools: &[ToolDefinition]) -> u32 {
    tools.iter().fold(0_u32, |total, tool| {
        total
            .saturating_add(estimate_text(&tool.name))
            .saturating_add(estimate_text(&tool.description))
            .saturating_add(estimate_text(&tool.parameters.to_string()))
            .saturating_add(MESSAGE_OVERHEAD_TOKENS)
    })
}

fn estimate_text(value: &str) -> u32 {
    u32::try_from(value.len()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::{MAX_HISTORY_MESSAGES, build_context};
    use crate::conversation::{ContextMessage, ConversationError, ConversationRole};

    #[test]
    fn includes_complete_turns_in_chronological_order() {
        let messages = vec![
            message(ConversationRole::User, "first"),
            message(ConversationRole::Assistant, "answer"),
            message(ConversationRole::User, "second"),
        ];

        let plan = build_context("system", &messages, &[], 1_000, 200).unwrap();

        assert_eq!(plan.messages, messages);
        assert_eq!(plan.requested_output_tokens, 200);
    }

    #[test]
    fn stops_before_oversized_recent_turn_instead_of_skipping_it() {
        let messages = vec![
            message(ConversationRole::User, "old"),
            message(ConversationRole::Assistant, "old answer"),
            message(ConversationRole::User, &"x".repeat(500)),
            message(ConversationRole::Assistant, "recent answer"),
            message(ConversationRole::User, "current"),
        ];

        let plan = build_context("system", &messages, &[], 600, 100).unwrap();

        assert_eq!(
            plan.messages,
            vec![message(ConversationRole::User, "current")]
        );
    }

    #[test]
    fn retains_unanswered_user_messages_as_standalone_units() {
        let messages = vec![
            message(ConversationRole::User, "failed request"),
            message(ConversationRole::User, "try again"),
        ];

        let plan = build_context("system", &messages, &[], 1_000, 200).unwrap();

        assert_eq!(plan.messages, messages);
    }

    #[test]
    fn rejects_current_input_that_cannot_fit_without_truncation() {
        let messages = vec![message(ConversationRole::User, &"x".repeat(600))];

        let error = build_context("system", &messages, &[], 800, 200).unwrap_err();

        assert!(matches!(error, ConversationError::InputTooLarge));
    }

    #[test]
    fn applies_output_cap_and_history_message_cap() {
        let mut messages = (0..MAX_HISTORY_MESSAGES + 10)
            .map(|index| message(ConversationRole::User, &format!("message-{index}")))
            .collect::<Vec<_>>();
        messages.push(message(ConversationRole::User, "current"));

        let plan = build_context("system", &messages, &[], 100_000, 8_000).unwrap();

        assert_eq!(plan.requested_output_tokens, 2_048);
        assert_eq!(plan.messages.len(), MAX_HISTORY_MESSAGES + 1);
        assert_eq!(plan.messages[0].content.as_deref(), Some("message-10"));
    }

    #[test]
    fn counts_utf8_bytes_conservatively() {
        let messages = vec![message(ConversationRole::User, "🙂")];

        let plan = build_context("é", &messages, &[], 1_000, 200).unwrap();

        assert_eq!(plan.estimated_input_tokens, 22);
    }

    fn message(role: ConversationRole, content: &str) -> ContextMessage {
        ContextMessage {
            role,
            content: Some(content.to_owned()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}
