use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    api_token::ApiTokenMetadata,
    conversation::{ApprovalSummary, ConversationStatus, ConversationSummary},
    model::{ModelProfile, ModelProvider, catalog::SelectableModels},
    reminder::{Reminder, ReminderStatus},
};

use super::outcome::{PlainDisplay, PresentedApproval};

const REMINDER_PREVIEW_CHARS: usize = 80;

pub(crate) fn api_tokens(tokens: &[ApiTokenMetadata], now: DateTime<Utc>) -> String {
    if tokens.is_empty() {
        return "No API tokens.".to_owned();
    }

    tokens
        .iter()
        .map(|token| {
            let status = if token.revoked_at.is_some() {
                "revoked"
            } else if token.expires_at <= now {
                "expired"
            } else {
                "active"
            };
            format!(
                "{} | {} | {status} | created {} | expires {}",
                token.id,
                token.label,
                token.created_at.format("%Y-%m-%d"),
                token.expires_at.format("%Y-%m-%d")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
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

pub(crate) fn providers(providers: &[ModelProvider]) -> String {
    if providers.is_empty() {
        return "No model providers are configured.".to_owned();
    }
    providers
        .iter()
        .map(|provider| {
            format!(
                "{}: {} {} ({})",
                provider.name,
                provider.kind.as_str(),
                provider.base_url,
                if provider.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn selectable_models(models: &SelectableModels) -> String {
    let heading = if models.selection_unavailable {
        "Your selected model is unavailable. Choose another with /model <alias>, or use /model_reset."
    } else if models.follows_default {
        "Available models (following administrator default):"
    } else {
        "Available models:"
    };
    let choices = models
        .models
        .iter()
        .map(|model| {
            let mut markers = Vec::new();
            if model.is_current {
                markers.push("current");
            }
            if model.is_default {
                markers.push("default");
            }
            let marker = if markers.is_empty() {
                String::new()
            } else {
                format!(" ({})", markers.join(", "))
            };
            format!(
                "{} [{}]{marker}",
                model.alias,
                model.capabilities.names().join(",")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{heading}\n{choices}")
}

pub(crate) fn model_catalog(default: &ModelProfile, models: &[ModelProfile]) -> String {
    models
        .iter()
        .map(|model| {
            let marker = if model.alias == default.alias {
                "default"
            } else if model.enabled && model.provider.enabled {
                "enabled"
            } else {
                "disabled"
            };
            format!(
                "{}: {}/{} [{}] ({marker})",
                model.alias,
                model.provider.name,
                model.model_id,
                model.capabilities.names().join(",")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn reminders(reminders: &[Reminder], timezone: Tz) -> String {
    if reminders.is_empty() {
        return "No matching reminders.".to_owned();
    }
    reminders
        .iter()
        .map(|reminder| {
            let status = match reminder.status {
                ReminderStatus::Pending => "pending",
                ReminderStatus::Processing => "delivery in progress",
                ReminderStatus::Delivered => "delivered",
                ReminderStatus::Cancelled => "cancelled",
            };
            format!(
                "{} | {} | {} | {}",
                reminder.id,
                reminder.due_at.with_timezone(&timezone).to_rfc3339(),
                status,
                truncate_chars(&reminder.content, REMINDER_PREVIEW_CHARS)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn approvals(approvals: Vec<ApprovalSummary>, timezone: Tz) -> Vec<PresentedApproval> {
    approvals
        .into_iter()
        .map(|approval| {
            let text = format!(
                "Approval {}\n{}\nExpires: {}",
                approval.id,
                approval.summary,
                DateTime::from_timestamp(approval.expires_at_unix, 0).map_or_else(
                    || "unknown".to_owned(),
                    |value| value.with_timezone(&timezone).to_rfc3339(),
                )
            );
            PresentedApproval {
                id: approval.id,
                display: PlainDisplay::one(text),
            }
        })
        .collect()
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let preview = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use crate::{
        api_token::{ApiTokenId, ApiTokenMetadata},
        conversation::{ApprovalSummary, ConversationStatus, ConversationSummary},
        identity::UserId,
        model::{
            ModelCapabilities,
            catalog::{SelectableModel, SelectableModels},
        },
        reminder::{Reminder, ReminderStatus},
        transport::test_delivery_target,
    };

    use super::{api_tokens, approvals, history, reminders, selectable_models, truncate_chars};

    #[test]
    fn formats_api_token_metadata_without_credentials() {
        let now = Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap();
        let id = ApiTokenId::try_from("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let output = api_tokens(
            &[
                ApiTokenMetadata {
                    id,
                    label: "work laptop".into(),
                    created_at: now,
                    expires_at: now + chrono::TimeDelta::days(90),
                    revoked_at: None,
                },
                ApiTokenMetadata {
                    id,
                    label: "old token".into(),
                    created_at: now,
                    expires_at: now,
                    revoked_at: Some(now),
                },
            ],
            now,
        );

        assert!(output.contains("work laptop | active"));
        assert!(output.contains("old token | revoked"));
        assert!(!output.contains("amx_v1"));
        assert_eq!(api_tokens(&[], now), "No API tokens.");
    }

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

    #[test]
    fn formats_only_safe_selectable_model_details() {
        let output = selectable_models(&SelectableModels {
            models: vec![SelectableModel {
                alias: "companion".into(),
                capabilities: ModelCapabilities {
                    tools: true,
                    vision: true,
                    ..Default::default()
                },
                is_default: true,
                is_current: true,
            }],
            follows_default: true,
            selection_unavailable: false,
        });

        assert_eq!(
            output,
            "Available models (following administrator default):\ncompanion [text,tools,vision] (current, default)"
        );
        assert!(!output.contains("http"));
    }

    #[test]
    fn formats_reminders_in_the_users_timezone_and_bounds_unicode() {
        let due_at = Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap();
        let reminder = Reminder {
            id: uuid::Uuid::nil(),
            user_id: UserId::from_i64(1),
            delivery_target: test_delivery_target("1"),
            content: "Call Mom".into(),
            creation_idempotency_key: "create".into(),
            cancellation_idempotency_key: None,
            due_at,
            status: ReminderStatus::Pending,
            attempt_count: 0,
            next_attempt_at: due_at,
            claimed_at: None,
            last_error: None,
            created_at: due_at,
            delivered_at: None,
            cancelled_at: None,
        };

        let output = reminders(&[reminder], chrono_tz::America::New_York);
        assert!(output.contains("2026-08-05T12:00:00-04:00"));
        assert!(output.contains("Call Mom"));
        assert_eq!(truncate_chars("🙂🙂🙂", 2), "🙂🙂...");
    }

    #[test]
    fn presents_approval_expiry_in_the_users_timezone() {
        let values = approvals(
            vec![ApprovalSummary {
                id: "approval-1".into(),
                summary: "Cancel reminder".into(),
                expires_at_unix: 1_786_000_000,
            }],
            chrono_tz::America::New_York,
        );

        assert_eq!(values[0].id, "approval-1");
        assert!(values[0].display.render().contains("Expires: 2026-08-06T"));
        assert!(values[0].display.render().contains("-04:00"));
    }
}
