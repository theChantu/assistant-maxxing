//! How conversation command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    conversation::{
        ConversationStatus, ConversationSummary,
        search::{Exchange, HistoryMatch},
    },
};

/// A message time from history search, stored as "YYYY-MM-DD HH:MM:SS" in UTC, as the owner
/// reads it.
fn message_time(date_utc: &str, timezone: Tz, now: DateTime<Utc>) -> String {
    chrono::NaiveDateTime::parse_from_str(date_utc, "%Y-%m-%d %H:%M:%S").map_or_else(
        |_| "unknown time".to_owned(),
        |at| short_time(at.and_utc(), timezone, now),
    )
}

fn match_heading(hit: &HistoryMatch, timezone: Tz, now: DateTime<Utc>) -> String {
    let related = if hit.related { " (related)" } else { "" };
    format!(
        "{} | {}{related}",
        message_time(&hit.date_utc, timezone, now),
        hit.role
    )
}

const NO_MATCHES: &str = "No matching conversation messages.";

pub(crate) fn history_matches(
    matches: &[HistoryMatch],
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    if matches.is_empty() {
        return NO_MATCHES.to_owned();
    }
    matches
        .iter()
        .map(|hit| {
            format!(
                "{}\n“{}”",
                match_heading(hit, timezone, now),
                hit.excerpt.replace(char::is_control, " ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Search results to open, from `/history search`: each a click from its exchange or its
/// conversation.
pub(crate) fn history_matches_window(
    query: &str,
    matches: &[HistoryMatch],
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window =
        Window::new("Found in history", format!("/history search {query}")).empty(NO_MATCHES);
    for hit in matches {
        window = window.item(
            WindowItem::new(one_line(&hit.excerpt))
                .meta(match_heading(hit, timezone, now))
                .action(WindowAction::new(
                    "Show exchange",
                    format!("/history exchange {}", hit.message_id),
                    After::Open,
                ))
                .action(WindowAction::new(
                    "Open conversation",
                    format!("/history open {}", hit.conversation_id),
                    After::Close,
                )),
        );
    }
    window
}

/// An opened exchange, quoted, with the selected message marked.
pub(crate) fn exchange(exchange: &Exchange, timezone: Tz, now: DateTime<Utc>) -> String {
    let mut output = String::from("Exchange");
    for message in &exchange.messages {
        let marker = if message.message_id == exchange.message_id {
            "> "
        } else {
            ""
        };
        output.push_str(&format!(
            "\n\n{marker}{} | {}\n“{}”",
            message_time(&message.date_utc, timezone, now),
            message.role,
            safe_content(&message.content)
        ));
    }
    output
}

/// [`exchange`] as a window, with its conversation a click away.
pub(crate) fn exchange_window(exchange: &Exchange, timezone: Tz, now: DateTime<Utc>) -> Window {
    Window::new(
        "Exchange",
        format!("/history exchange {}", exchange.message_id),
    )
    .intro(self::exchange(exchange, timezone, now))
    .actions([WindowAction::new(
        "Open conversation",
        format!("/history open {}", exchange.conversation_id),
        After::Close,
    )])
}

/// When a conversation was last active, as the owner reads it.
fn updated(conversation: &ConversationSummary, timezone: Tz, now: DateTime<Utc>) -> String {
    short_unix_time(conversation.updated_at_unix, timezone, now)
}

pub(crate) fn history(
    conversations: &[ConversationSummary],
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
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
            let preview = conversation
                .preview
                .as_deref()
                .map(|preview| preview.replace(['\r', '\n'], " "))
                .unwrap_or_else(|| "(empty)".to_owned());
            format!(
                "{preview}\n{} | {status} | {} messages",
                updated(conversation, timezone, now),
                conversation.message_count
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    format!("Recent conversations:\n\n{lines}")
}

/// Recent conversations to open, export or delete, from `/history`.
pub(crate) fn history_window(
    conversations: &[ConversationSummary],
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window = Window::new("Conversations", "/history")
        .intro("Search older ones with /history search <phrase>.")
        .empty("No conversation history yet.");
    for conversation in conversations {
        let id = &conversation.id;
        let mut meta = format!(
            "{} · {} messages",
            updated(conversation, timezone, now),
            conversation.message_count
        );
        if conversation.status == ConversationStatus::Archived {
            meta.push_str(" · archived");
        }
        let label = conversation
            .preview
            .as_deref()
            .map_or_else(|| "(empty)".to_owned(), one_line);
        window = window.item(
            WindowItem::new(label)
                .meta(meta)
                .action(WindowAction::new(
                    "Open",
                    format!("/history open {id}"),
                    After::Close,
                ))
                .action(WindowAction::new(
                    "Export",
                    format!("/history export {id}"),
                    After::Close,
                ))
                // Closes, so the chat behind reloads when the open conversation was the one.
                .action(
                    WindowAction::new(
                        "Delete",
                        format!("/history delete {id} confirm"),
                        After::Close,
                    )
                    .confirmed(),
                ),
        );
    }
    window
}

#[cfg(test)]
mod tests {

    use crate::conversation::{ConversationStatus, ConversationSummary};

    use super::*;

    #[test]
    fn formats_history_without_internal_model_details() {
        let now = DateTime::from_timestamp(1_786_000_000, 0).unwrap();
        let conversation = [ConversationSummary {
            id: "550e8400-e29b-41d4-a716-446655440000".into(),
            status: ConversationStatus::Active,
            message_count: 2,
            preview: Some("Hello\nthere".into()),
            created_at_unix: 1_786_000_000,
            updated_at_unix: 1_786_000_000,
        }];
        let output = history(&conversation, chrono_tz::UTC, now);

        crate::command::readable::assert_readable(&output);
        assert!(output.contains("Hello there\nAug 6 07:06 | active | 2 messages"));
        assert!(output.contains("Hello there"));
        assert!(!output.contains("provider"));
        assert_eq!(
            history(&[], chrono_tz::UTC, now),
            "No conversation history yet."
        );

        let window = history_window(
            &[ConversationSummary {
                id: "550e8400-e29b-41d4-a716-446655440000".into(),
                status: ConversationStatus::Archived,
                message_count: 2,
                preview: Some("Hello\nthere".into()),
                created_at_unix: 1_786_000_000,
                updated_at_unix: 1_786_000_000,
            }],
            chrono_tz::UTC,
            now,
        );
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        let item = &window.items[0];
        assert_eq!(item.label, "Hello there");
        assert!(
            item.meta
                .as_deref()
                .unwrap()
                .ends_with("2 messages · archived")
        );
        assert!(item.actions[2].confirm);
    }

    #[test]
    fn search_results_and_exchanges_open_without_showing_ids() {
        use crate::conversation::search::{Exchange, ExchangeMessage, HistoryMatch};

        let now = DateTime::from_timestamp(1_786_000_000, 0).unwrap();
        let message_id = "8d0b1e55-34a5-4c39-9a59-3a8f0a7c2b10";
        let conversation_id = "6f1c1c55-34a5-4c39-9a59-3a8f0a7c2b10";
        let hits = [HistoryMatch {
            message_id: message_id.into(),
            conversation_id: conversation_id.into(),
            date_utc: "2026-08-06 07:06:40".into(),
            role: "user".into(),
            excerpt: "Walked the\npuppy".into(),
            related: true,
        }];
        let new_york = chrono_tz::America::New_York;
        let text = history_matches(&hits, new_york, now);
        crate::command::readable::assert_readable(&text);
        assert_eq!(text, "Aug 6 03:06 | user (related)\n“Walked the puppy”");

        let window = history_matches_window("puppy", &hits, new_york, now);
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(
            window.items[0].actions[0].command,
            format!("/history exchange {message_id}")
        );

        let exchange = Exchange {
            conversation_id: conversation_id.into(),
            message_id: message_id.into(),
            messages: vec![ExchangeMessage {
                message_id: message_id.into(),
                date_utc: "2026-08-06 07:06:40".into(),
                role: "user".into(),
                content: "Walked the puppy".into(),
            }],
        };
        let window = exchange_window(&exchange, new_york, now);
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert!(
            window
                .intro
                .unwrap()
                .contains("> Aug 6 03:06 | user\n“Walked the puppy”")
        );
    }
}
