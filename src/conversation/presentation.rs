//! How conversation command results are shown to the owner.

use chrono::{DateTime, Utc};

use crate::{
    command::presentation::*,
    conversation::{ConversationStatus, ConversationSummary},
};

pub(crate) fn history_matches(matches: &[crate::conversation::search::HistoryMatch]) -> String {
    if matches.is_empty() {
        return "No matching conversation messages.".to_owned();
    }
    matches
        .iter()
        .map(|hit| {
            let excerpt = hit.excerpt.replace(char::is_control, " ");
            format!(
                "{} UTC | {}\n“{}”\n/history exchange {}\n/history open {}",
                hit.date_utc, hit.role, excerpt, hit.message_id, hit.conversation_id
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// An opened exchange, quoted, with the selected message marked.
pub(crate) fn exchange(exchange: &crate::conversation::search::Exchange) -> String {
    let mut output = format!("Conversation {}", exchange.conversation_id);
    for message in &exchange.messages {
        let marker = if message.message_id == exchange.message_id {
            "> "
        } else {
            ""
        };
        output.push_str(&format!(
            "\n\n{marker}{} UTC | {}\n“{}”",
            message.date_utc,
            message.role,
            safe_content(&message.content)
        ));
    }
    output.push_str(&format!("\n\n/history open {}", exchange.conversation_id));
    output
}

pub(crate) fn history(conversations: &[ConversationSummary]) -> String {
    if conversations.is_empty() {
        return "No conversation history yet.".to_owned();
    }

    let lines = conversations
        .iter()
        .map(|conversation| {
            let status = match conversation.status {
                ConversationStatus::Active => "active",
                ConversationStatus::Archived => "archived",
            };
            let timestamp = DateTime::<Utc>::from_timestamp(conversation.updated_at_unix, 0)
                .map(|value| value.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "invalid timestamp".to_owned());
            let preview = conversation
                .preview
                .as_deref()
                .map(|preview| preview.replace(['\r', '\n'], " "))
                .unwrap_or_else(|| "(empty)".to_owned());
            format!(
                "{}\n{timestamp} | {status} | {} messages\n{preview}",
                conversation.id, conversation.message_count
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    format!("Recent conversations:\n\n{lines}")
}

#[cfg(test)]
mod tests {

    use crate::conversation::{ConversationStatus, ConversationSummary};

    use super::*;

    #[test]
    fn formats_history_without_internal_model_details() {
        let output = history(&[ConversationSummary {
            id: "550e8400-e29b-41d4-a716-446655440000".into(),
            status: ConversationStatus::Active,
            message_count: 2,
            preview: Some("Hello\nthere".into()),
            created_at_unix: 1_786_000_000,
            updated_at_unix: 1_786_000_000,
        }]);

        assert!(output.contains("active | 2 messages"));
        assert!(output.contains("Hello there"));
        assert!(!output.contains("provider"));
        assert_eq!(history(&[]), "No conversation history yet.");
    }
}
