use std::io::{self, Write};

use chrono::{DateTime, Utc};
use teloxide::{
    prelude::{Bot, Message, Requester},
    types::InputFile,
};
use uuid::Uuid;

use crate::{
    conversation::{
        ConversationError, ConversationStatus, ConversationSummary, service::ConversationService,
    },
    identity::User,
};

use super::TelegramError;

const HISTORY_LIMIT: u32 = 10;
const MAX_EXPORT_BYTES: usize = 10 * 1024 * 1024;

pub(super) async fn new_conversation(
    bot: &Bot,
    message: &Message,
    conversations: &ConversationService,
    user: &User,
) -> Result<(), TelegramError> {
    let id = conversations
        .new_conversation(user.id, message.chat.id.0, Utc::now())
        .await?;
    bot.send_message(message.chat.id, format!("Started a new conversation: {id}"))
        .await?;
    Ok(())
}

pub(super) async fn history(
    bot: &Bot,
    message: &Message,
    conversations: &ConversationService,
    user: &User,
) -> Result<(), TelegramError> {
    let history = conversations
        .list_conversations(user.id, message.chat.id.0, HISTORY_LIMIT)
        .await?;
    bot.send_message(message.chat.id, format_history(&history))
        .await?;
    Ok(())
}

pub(super) async fn open(
    bot: &Bot,
    message: &Message,
    conversations: &ConversationService,
    user: &User,
    id: Option<&str>,
) -> Result<(), TelegramError> {
    let Some(id) = id.filter(|id| valid_conversation_id(id)) else {
        return send_usage(bot, message, "/history_open <conversation-id>").await;
    };
    match conversations
        .activate_conversation(user.id, message.chat.id.0, id, Utc::now())
        .await
    {
        Ok(()) => {
            bot.send_message(message.chat.id, format!("Resumed conversation: {id}"))
                .await?;
        }
        Err(ConversationError::NotFound) => {
            bot.send_message(message.chat.id, "Conversation not found.")
                .await?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(super) async fn delete(
    bot: &Bot,
    message: &Message,
    conversations: &ConversationService,
    user: &User,
    arguments: &str,
) -> Result<(), TelegramError> {
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    let [target, "confirm"] = fields.as_slice() else {
        return send_usage(
            bot,
            message,
            "/history_delete <conversation-id|current> confirm",
        )
        .await;
    };
    let target = if *target == "current" {
        None
    } else if valid_conversation_id(target) {
        Some(*target)
    } else {
        return send_usage(
            bot,
            message,
            "/history_delete <conversation-id|current> confirm",
        )
        .await;
    };
    match conversations
        .delete_conversation(user.id, message.chat.id.0, target)
        .await
    {
        Ok(()) => {
            bot.send_message(message.chat.id, "Conversation permanently deleted.")
                .await?;
        }
        Err(ConversationError::NotFound) => {
            bot.send_message(message.chat.id, "Conversation not found.")
                .await?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(super) async fn export(
    bot: &Bot,
    message: &Message,
    conversations: &ConversationService,
    user: &User,
    target: Option<&str>,
) -> Result<(), TelegramError> {
    let target = match target {
        Some("all") => None,
        Some(id) if valid_conversation_id(id) => Some(id),
        Some(_) | None => {
            return send_usage(bot, message, "/history_export <conversation-id|all>").await;
        }
    };
    let export = match conversations
        .export_conversations(user.id, message.chat.id.0, target)
        .await
    {
        Ok(export) => export,
        Err(ConversationError::NotFound) => {
            bot.send_message(message.chat.id, "Conversation history is empty.")
                .await?;
            return Ok(());
        }
        Err(ConversationError::ExportTooLarge) => {
            bot.send_message(
                message.chat.id,
                "Conversation export exceeds the export limit.",
            )
            .await?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let Some(data) = serialize_export(&export)? else {
        bot.send_message(
            message.chat.id,
            "Conversation export exceeds the 10 MiB export limit.",
        )
        .await?;
        return Ok(());
    };
    let name = target
        .map(|id| format!("conversation-{id}.json"))
        .unwrap_or_else(|| "conversation-history.json".to_owned());
    bot.send_document(message.chat.id, InputFile::memory(data).file_name(name))
        .await?;
    Ok(())
}

fn format_history(history: &[ConversationSummary]) -> String {
    if history.is_empty() {
        return "No conversation history yet.".to_owned();
    }

    let lines = history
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

fn valid_conversation_id(value: &str) -> bool {
    Uuid::parse_str(value).is_ok()
}

fn serialize_export(
    export: &crate::conversation::ConversationExport,
) -> Result<Option<Vec<u8>>, serde_json::Error> {
    let mut writer = LimitedWriter::new(MAX_EXPORT_BYTES);
    match serde_json::to_writer_pretty(&mut writer, export) {
        Ok(()) => Ok(Some(writer.bytes)),
        Err(_) if writer.exceeded => Ok(None),
        Err(error) => Err(error),
    }
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl LimitedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(buffer.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("conversation export limit exceeded"));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn send_usage(bot: &Bot, message: &Message, usage: &str) -> Result<(), TelegramError> {
    bot.send_message(message.chat.id, usage).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::{LimitedWriter, format_history, valid_conversation_id};
    use crate::conversation::{ConversationStatus, ConversationSummary};

    #[test]
    fn formats_history_without_logging_or_internal_model_details() {
        let output = format_history(&[ConversationSummary {
            id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            status: ConversationStatus::Active,
            message_count: 2,
            preview: Some("Hello\nthere".to_owned()),
            created_at_unix: 1_786_000_000,
            updated_at_unix: 1_786_000_000,
        }]);

        assert!(output.contains("550e8400-e29b-41d4-a716-446655440000"));
        assert!(output.contains("active | 2 messages"));
        assert!(output.contains("Hello there"));
        assert!(!output.contains("provider"));
    }

    #[test]
    fn validates_full_conversation_ids() {
        assert!(valid_conversation_id(
            "550e8400-e29b-41d4-a716-446655440000"
        ));
        assert!(!valid_conversation_id("550e8400"));
    }

    #[test]
    fn bounds_serialized_export_bytes() {
        let mut writer = LimitedWriter::new(3);

        let error = writer.write_all(b"1234").unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert!(writer.exceeded);
        assert!(writer.bytes.is_empty());
    }
}
