//! How memory command results are shown to the owner.

use chrono::{DateTime, Utc};

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    memory::{MemoryOrigin, MemoryRecord, MemoryState},
};

const MEMORY_PREVIEW_CHARS: usize = 96;

const MAX_MEMORY_LIST_BYTES: usize = 8 * 1024;

pub(crate) fn memories(memories: &[MemoryRecord], now: DateTime<Utc>) -> String {
    if memories.is_empty() {
        return "No matching memories.".to_owned();
    }
    let mut output = String::from("Recent memories:");
    for memory in memories {
        let preview = memory
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let preview = safe_content(&preview);
        let scope = memory.project.as_ref().map_or_else(String::new, |project| {
            format!(
                " | project {}",
                truncate_chars(&safe_content(&project.name), MEMORY_PREVIEW_CHARS)
            )
        });
        let line = format!(
            "\n{} | {} | {} | {}{scope} | updated {} | {}",
            memory.id,
            memory.state_at(now).as_str(),
            memory.current_origin.as_str(),
            memory.category.as_str(),
            memory.updated_at.to_rfc3339(),
            truncate_chars(&preview, MEMORY_PREVIEW_CHARS)
        );
        if output.len().saturating_add(line.len()) > MAX_MEMORY_LIST_BYTES {
            output.push_str("\nAdditional memories omitted.");
            break;
        }
        output.push_str(&line);
    }
    output
}

/// Memories to browse, from `/memory [all|explicit|inferred]`.
pub(crate) fn memory_window(
    memories: &[MemoryRecord],
    filter: Option<&str>,
    timezone: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Window {
    let filter = filter.unwrap_or("all");
    let mut window = Window::new("Memories", format!("/memory {filter}"))
        .empty("No memories here. Save one with /remember <text>.")
        .view("All", "/memory all")
        .view("Explicit", "/memory explicit")
        .view("Inferred", "/memory inferred");
    for memory in memories {
        let mut meta = vec![
            memory.category.as_str().to_owned(),
            memory.current_origin.as_str().to_owned(),
        ];
        let state = memory.state_at(now);
        if state != MemoryState::Active {
            meta.push(state.as_str().to_owned());
        }
        let mut item = WindowItem::new(one_line(&memory.content)).meta(meta.join(" · "));
        if let Some(project) = &memory.project {
            item = item.detail(format!("Project: {}", one_line(&project.name)));
        }
        if let Some(expires_at) = memory.expires_at {
            item = item.detail(format!("Expires {}", short_time(expires_at, timezone, now)));
        }
        item = item.detail(format!(
            "Updated {} · Memory {}",
            short_time(memory.updated_at, timezone, now),
            memory.id
        ));
        item.actions = memory_actions(memory);
        window = window.item(item);
    }
    window
}

/// One memory in full, from `/memory show`, with what can be done to it.
pub(crate) fn memory_detail_window(record: &MemoryRecord, now: DateTime<Utc>) -> Window {
    let actions = memory_actions(record)
        .into_iter()
        .filter(|action| action.label != "Details");
    Window::new(
        truncate_chars(&one_line(&record.content), 48),
        format!("/memory show {}", record.id),
    )
    .intro(memory(record, now))
    .actions(actions)
}

fn memory_actions(memory: &MemoryRecord) -> Vec<WindowAction> {
    let id = &memory.id;
    vec![
        WindowAction::new("Edit", format!("/memory edit {id} "), After::Refresh)
            .asking("Replace with", safe_content(&memory.content)),
        WindowAction::new(
            "Set expiry",
            format!("/memory expire {id} "),
            After::Refresh,
        )
        .asking("Expire in how many days, or never", "never"),
        WindowAction::new("Details", format!("/memory show {id}"), After::Open),
        WindowAction::new(
            "Forget",
            format!("/memory forget {id} confirm"),
            After::Refresh,
        )
        .confirmed(),
    ]
}

/// Why each memory was given to the model for the latest answer.
pub(crate) fn answer_memories(
    answer: Option<&crate::memory::AnswerMemories>,
    timezone: chrono_tz::Tz,
) -> String {
    use crate::memory::{MemoryReason, MemoryState};

    let Some(answer) = answer else {
        return "Nothing has been answered in this conversation yet.".to_owned();
    };
    let answered = answer
        .answered_at
        .with_timezone(&timezone)
        .format("%Y-%m-%d %H:%M");
    if answer.memories.is_empty() {
        return format!("No memories were used for the answer of {answered}.");
    }
    let mut output = format!("Memories used for the answer of {answered}:");
    for memory in &answer.memories {
        let why = match (memory.reason, &memory.project) {
            (MemoryReason::Project, Some(project)) => format!(
                "standing preference of project \"{}\"",
                safe_content(&project.name)
            ),
            (MemoryReason::Project, None) => "standing preference of a project".to_owned(),
            (MemoryReason::Matched, Some(project)) => format!(
                "matched your message; limited to project \"{}\"",
                safe_content(&project.name)
            ),
            (MemoryReason::Matched, None) => "matched your message; general".to_owned(),
        };
        let since = match memory.state {
            MemoryState::Active => "",
            MemoryState::Superseded => " (since replaced)",
            MemoryState::Expired => " (since expired)",
        };
        let preview = memory
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        output.push_str(&format!(
            "\n- {} | {why}{since} | remembered {} | {}",
            memory.id,
            memory
                .created_at
                .with_timezone(&timezone)
                .format("%Y-%m-%d"),
            truncate_chars(&safe_content(&preview), MEMORY_PREVIEW_CHARS)
        ));
    }
    output.push_str("\nInspect one with /memory show <id>; undo a mistaken correction with /memory undo <id> confirm.");
    truncate_utf8_bytes(output, MAX_MEMORY_LIST_BYTES)
}

pub(crate) fn undone_correction(
    id: crate::memory::MemoryId,
    undone: &crate::memory::UndoneCorrection,
) -> String {
    match undone.restored.as_slice() {
        [] => format!("Deleted memory {id}. It replaced no earlier memory."),
        restored => format!(
            "Deleted memory {id}. These memories apply again: {}",
            restored
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Where a memory applies: everywhere, or only in conversations of its project.
fn memory_applies(memory: &MemoryRecord) -> String {
    match &memory.project {
        None => "Applies: everywhere".to_owned(),
        Some(project) if project.active => format!(
            "Applies: only in project \"{}\" ({})",
            safe_content(&project.name),
            project.id
        ),
        Some(project) => format!(
            "Applies: nowhere while project \"{}\" ({}) is archived",
            safe_content(&project.name),
            project.id
        ),
    }
}

pub(crate) fn memory(memory: &MemoryRecord, now: DateTime<Utc>) -> String {
    let mut fields = vec![
        format!("Memory {}", memory.id),
        format!("Current origin: {}", memory.current_origin.as_str()),
        format!("Created origin: {}", memory.created_origin.as_str()),
        format!("Category: {}", memory.category.as_str()),
        format!("State: {}", memory.state_at(now).as_str()),
        memory_applies(memory),
    ];
    if memory.current_origin == MemoryOrigin::Explicit {
        fields.push("Confidence: user-confirmed".to_owned());
    } else if let Some(confidence) = memory.confidence_millis {
        fields.push(format!(
            "Confidence: {}.{:03}",
            confidence / 1000,
            confidence % 1000
        ));
    }
    if memory.created_origin == MemoryOrigin::Inferred {
        if memory.current_origin == MemoryOrigin::Explicit
            && let Some(confidence) = memory.confidence_millis
        {
            fields.push(format!(
                "Initial inference confidence: {}.{:03}",
                confidence / 1000,
                confidence % 1000
            ));
        }
        if let Some(alias) = &memory.extractor_model_alias {
            fields.push(format!("Extractor alias: {}", safe_metadata(alias)));
        }
        if let Some(version) = &memory.extractor_version {
            fields.push(format!("Extractor version: {}", safe_metadata(version)));
        }
    }
    if let Some(source) = &memory.source {
        fields.push(format!("Source conversation: {}", source.conversation_id));
        fields.push(format!("Source message: {}", source.message_id));
    }
    if let Some(replacement) = memory.superseded_by {
        fields.push(format!("Superseded by: {replacement}"));
    }
    if let Some(expires_at) = memory.expires_at {
        fields.push(format!("Expires: {}", expires_at.to_rfc3339()));
    }
    fields.push(format!("Created: {}", memory.created_at.to_rfc3339()));
    fields.push(format!("Updated: {}", memory.updated_at.to_rfc3339()));
    fields.push(format!("Content:\n{}", safe_content(&memory.content)));
    fields.join("\n")
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use crate::memory::{
        MemoryCategory, MemoryId, MemoryLifecycle, MemoryOrigin, MemoryRecord, MemorySource,
    };

    use super::*;

    #[test]
    fn formats_bounded_memory_lists_and_full_safe_details() {
        let now = Utc
            .with_ymd_and_hms(2026, 8, 16, 12, 0, 0)
            .single()
            .unwrap();
        let record = MemoryRecord {
            id: "550e8400-e29b-41d4-a716-446655440000"
                .parse::<MemoryId>()
                .unwrap(),
            current_origin: MemoryOrigin::Inferred,
            created_origin: MemoryOrigin::Inferred,
            category: MemoryCategory::Preference,
            content: format!("A full line\n{}\u{1b}", "🙂".repeat(120)),
            lifecycle: MemoryLifecycle::Active,
            confidence_millis: Some(875),
            extractor_version: Some("v1\nunsafe".into()),
            extractor_model_alias: Some("memory-model".into()),
            source: Some(MemorySource::new("conversation-1", "message-1")),
            superseded_by: None,
            expires_at: None,
            created_at: now,
            updated_at: now,
            project: None,
        };

        let list = memories(std::slice::from_ref(&record), now);
        assert!(
            list.contains("550e8400-e29b-41d4-a716-446655440000 | active | inferred | preference")
        );
        assert!(list.contains("updated 2026-08-16T12:00:00+00:00"));
        assert!(list.contains("..."));
        assert!(list.len() < 8 * 1024);
        assert!(!list.contains('\u{1b}'));

        let detail = memory(&record, now);
        assert!(detail.contains(&"🙂".repeat(120)));
        assert!(!detail.contains('\u{1b}'));
        assert!(detail.contains("Confidence: 0.875"));
        assert!(detail.contains("Source conversation: conversation-1"));
        assert!(detail.contains("Source message: message-1"));
        assert!(detail.contains("Extractor version: v1?unsafe"));

        let window = memory_window(
            std::slice::from_ref(&record),
            Some("inferred"),
            chrono_tz::UTC,
            now,
        );
        crate::command::window::assert_commands_parse(&window);
        assert_eq!(window.source, "/memory inferred");
        let item = &window.items[0];
        assert_eq!(item.meta.as_deref(), Some("preference · inferred"));
        assert!(!item.label.contains('\n') && !item.label.contains('\u{1b}'));
        let forget = item.actions.last().unwrap();
        assert!(forget.confirm && forget.command.ends_with(" confirm"));

        let detail = memory_detail_window(&record, now);
        crate::command::window::assert_commands_parse(&detail);
        assert!(detail.intro.unwrap().contains("Confidence: 0.875"));
        assert!(detail.items.iter().all(|item| item.label != "Details"));
    }

    #[test]
    fn explains_why_each_memory_applied_and_what_undo_restored() {
        use crate::memory::{
            AnswerMemories, AppliedMemory, MemoryProject, MemoryReason, MemoryState,
            UndoneCorrection,
        };

        let at = Utc
            .with_ymd_and_hms(2026, 8, 16, 12, 30, 0)
            .single()
            .unwrap();
        let parking: MemoryId = "550e8400-e29b-41d4-a716-446655440000".parse().unwrap();
        let balcony: MemoryId = "550e8400-e29b-41d4-a716-446655440001".parse().unwrap();
        let answer = AnswerMemories {
            answered_at: at,
            memories: vec![
                AppliedMemory {
                    id: balcony,
                    content: "Prefers a\nbalcony".into(),
                    reason: MemoryReason::Matched,
                    project: None,
                    state: MemoryState::Superseded,
                    created_at: at,
                },
                AppliedMemory {
                    id: parking,
                    content: "Parking matters".into(),
                    reason: MemoryReason::Project,
                    project: Some(MemoryProject {
                        id: "550e8400-e29b-41d4-a716-446655440002".parse().unwrap(),
                        name: "Apartment search".into(),
                        active: true,
                    }),
                    state: MemoryState::Active,
                    created_at: at,
                },
            ],
        };
        assert_eq!(
            answer_memories(Some(&answer), chrono_tz::Europe::London),
            format!(
                "Memories used for the answer of 2026-08-16 13:30:\n\
                 - {balcony} | matched your message; general (since replaced) | remembered 2026-08-16 | Prefers a balcony\n\
                 - {parking} | standing preference of project \"Apartment search\" | remembered 2026-08-16 | Parking matters\n\
                 Inspect one with /memory show <id>; undo a mistaken correction with /memory undo <id> confirm."
            )
        );
        assert_eq!(
            answer_memories(None, chrono_tz::UTC),
            "Nothing has been answered in this conversation yet."
        );
        assert_eq!(
            undone_correction(
                parking,
                &UndoneCorrection {
                    restored: vec![balcony]
                }
            ),
            format!("Deleted memory {parking}. These memories apply again: {balcony}")
        );
    }
}
