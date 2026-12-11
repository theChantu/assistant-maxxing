//! How memory command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    memory::{MemoryOrigin, MemoryRecord, MemoryState},
};

const MEMORY_PREVIEW_CHARS: usize = 96;

const MAX_MEMORY_LIST_BYTES: usize = 8 * 1024;

pub(crate) fn memories(memories: &[MemoryRecord], timezone: Tz, now: DateTime<Utc>) -> String {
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
            "\n{} | {} | {} | {}{scope} | updated {}",
            truncate_chars(&preview, MEMORY_PREVIEW_CHARS),
            memory.state_at(now).as_str(),
            memory.current_origin.as_str(),
            memory.category.as_str(),
            short_time(memory.updated_at, timezone, now),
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
            "Updated {}",
            short_time(memory.updated_at, timezone, now)
        ));
        item.actions = memory_actions(memory);
        window = window.item(item);
    }
    window
}

/// One memory in full, from `/memory show`, with what can be done to it.
pub(crate) fn memory_detail_window(
    record: &MemoryRecord,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let actions = memory_actions(record)
        .into_iter()
        .filter(|action| action.label != "Details");
    Window::new(
        truncate_chars(&one_line(&record.content), 48),
        format!("/memory show {}", record.id),
    )
    .intro(memory(record, timezone, now))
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

/// Why each memory was given to the model for the latest answer, from `/memory why`.
pub(crate) fn answer_memories(
    answer: Option<&crate::memory::AnswerMemories>,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let Some(answer) = answer else {
        return NOTHING_ANSWERED.to_owned();
    };
    let answered = short_time(answer.answered_at, timezone, now);
    if answer.memories.is_empty() {
        return format!("No memories were used for the answer of {answered}.");
    }
    let mut output = format!("Memories used for the answer of {answered}:");
    for memory in &answer.memories {
        output.push_str(&format!(
            "\n- {} | {} | remembered {}",
            truncate_chars(&one_line(&memory.content), MEMORY_PREVIEW_CHARS),
            applied_why(memory),
            short_time(memory.created_at, timezone, now),
        ));
    }
    output.push_str(
        "\nOpen /memory why in the workspace to inspect one or undo a mistaken correction.",
    );
    truncate_utf8_bytes(output, MAX_MEMORY_LIST_BYTES)
}

/// [`answer_memories`] as a window, with each memory's details and undo a click away.
pub(crate) fn answer_memories_window(
    answer: Option<&crate::memory::AnswerMemories>,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window =
        Window::new("Memories behind the last answer", "/memory why").empty(NOTHING_ANSWERED);
    let Some(answer) = answer else {
        return window;
    };
    window = window.intro(format!(
        "The answer of {} used these memories.",
        short_time(answer.answered_at, timezone, now)
    ));
    for memory in &answer.memories {
        let id = &memory.id;
        let mut item = WindowItem::new(one_line(&memory.content))
            .meta(applied_why(memory))
            .detail(format!(
                "Remembered {}",
                short_time(memory.created_at, timezone, now)
            ));
        item.actions = vec![
            WindowAction::new("Details", format!("/memory show {id}"), After::Open),
            WindowAction::new(
                "Undo correction",
                format!("/memory undo {id} confirm"),
                After::Refresh,
            )
            .confirmed(),
        ];
        window = window.item(item);
    }
    window
}

const NOTHING_ANSWERED: &str = "Nothing has been answered in this conversation yet.";

/// Why a memory was given to the model, and whether it still holds.
fn applied_why(memory: &crate::memory::AppliedMemory) -> String {
    use crate::memory::{MemoryReason, MemoryState};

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
    format!("{why}{since}")
}

/// What undoing a correction did.
pub(crate) fn undone_correction(undone: &crate::memory::UndoneCorrection) -> String {
    match undone.restored.len() {
        0 => "Deleted that memory. It replaced no earlier memory.".to_owned(),
        1 => "Deleted that memory. The memory it replaced applies again.".to_owned(),
        count => format!("Deleted that memory. The {count} memories it replaced apply again."),
    }
}

/// Where a memory applies: everywhere, or only in conversations of its project.
fn memory_applies(memory: &MemoryRecord) -> String {
    match &memory.project {
        None => "Applies: everywhere".to_owned(),
        Some(project) if project.active => format!(
            "Applies: only in project \"{}\"",
            safe_content(&project.name)
        ),
        Some(project) => format!(
            "Applies: nowhere while project \"{}\" is archived",
            safe_content(&project.name)
        ),
    }
}

pub(crate) fn memory(memory: &MemoryRecord, timezone: Tz, now: DateTime<Utc>) -> String {
    let mut fields = vec![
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
    if memory.source.is_some() {
        fields.push("Source: learned from a conversation".to_owned());
    }
    if memory.superseded_by.is_some() {
        fields.push("Replaced by a newer memory".to_owned());
    }
    if let Some(expires_at) = memory.expires_at {
        fields.push(format!(
            "Expires: {}",
            short_time(expires_at, timezone, now)
        ));
    }
    fields.push(format!(
        "Created: {}",
        short_time(memory.created_at, timezone, now)
    ));
    fields.push(format!(
        "Updated: {}",
        short_time(memory.updated_at, timezone, now)
    ));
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

        let list = memories(std::slice::from_ref(&record), chrono_tz::UTC, now);
        crate::command::readable::assert_readable(&list);
        assert!(list.contains("... | active | inferred | preference | updated Aug 16 12:00"));
        assert!(list.contains("..."));
        assert!(list.len() < 8 * 1024);
        assert!(!list.contains('\u{1b}'));

        let detail = memory(&record, chrono_tz::UTC, now);
        crate::command::readable::assert_readable(&detail);
        assert!(detail.contains(&"🙂".repeat(120)));
        assert!(!detail.contains('\u{1b}'));
        assert!(detail.contains("Confidence: 0.875"));
        assert!(detail.contains("Source: learned from a conversation"));
        assert!(!detail.contains("conversation-1"));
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

        crate::command::readable::assert_window_readable(&window);

        let detail = memory_detail_window(&record, chrono_tz::UTC, now);
        crate::command::window::assert_commands_parse(&detail);
        crate::command::readable::assert_window_readable(&detail);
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
        let london = chrono_tz::Europe::London;
        assert_eq!(
            answer_memories(Some(&answer), london, at),
            "Memories used for the answer of Aug 16 13:30:\n\
             - Prefers a balcony | matched your message; general (since replaced) | remembered Aug 16 13:30\n\
             - Parking matters | standing preference of project \"Apartment search\" | remembered Aug 16 13:30\n\
             Open /memory why in the workspace to inspect one or undo a mistaken correction."
        );
        assert_eq!(
            answer_memories(None, chrono_tz::UTC, at),
            "Nothing has been answered in this conversation yet."
        );

        let window = answer_memories_window(Some(&answer), london, at);
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(window.items[1].label, "Parking matters");
        assert_eq!(
            window.items[1].actions[1].command,
            format!("/memory undo {parking} confirm")
        );
        assert!(window.items[1].actions[1].confirm);

        assert_eq!(
            undone_correction(&UndoneCorrection {
                restored: vec![balcony]
            }),
            "Deleted that memory. The memory it replaced applies again."
        );
    }
}
