use super::{
    ChatEntry, RoutineActionControlItem, RoutineDashboardControlItem, RoutineOperation,
    RoutineRunControlItem, Tab, TodayControlItem, TodayOperation, WorkspaceState,
    action_decision_command, command_hints, configured_game_command, format_actions,
    format_response, format_routine_dashboard_item, format_routine_run, format_routines,
    format_today, game_executable_path, render_chat, render_markdown, routine_operation_command,
    today_delivery_toggle_command, today_operation_command,
};
use crate::terminal::control::GameSessionLaunch;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;

use super::theme::Role;

#[test]
fn tabs_cycle_in_both_directions() {
    assert_eq!(Tab::Chat.previous(), Tab::Status);
    assert_eq!(Tab::Status.next(), Tab::Chat);
    assert_eq!(Tab::Chat.next(), Tab::Today);
    assert_eq!(Tab::Todos.previous(), Tab::Today);
    assert_eq!(Tab::Approvals.next(), Tab::Actions);
    assert_eq!(Tab::Actions.next(), Tab::Routines);
    assert_eq!(Tab::Inbox.previous(), Tab::Routines);
}

#[test]
fn game_executable_defaults_to_a_sibling_and_requires_absolute_override() {
    let assistant = if cfg!(windows) {
        std::path::Path::new(r"C:\apps\assistant-maxxing.exe")
    } else {
        std::path::Path::new("/apps/assistant-maxxing")
    };
    let expected = assistant
        .parent()
        .unwrap()
        .join(format!("assistant-game{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(game_executable_path(assistant, None).unwrap(), expected);
    assert!(game_executable_path(assistant, Some("relative-game".into())).is_err());
}

#[test]
fn game_command_receives_only_the_ephemeral_api_handoff() {
    let session = GameSessionLaunch {
        session_id: "session-id".to_owned(),
        api_url: "http://127.0.0.1:3000".to_owned(),
        credential: "temporary-game-credential".to_owned(),
    };
    let command = configured_game_command(std::path::Path::new("assistant-game"), &session);
    let environment = command
        .as_std()
        .get_envs()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.map(|value| value.to_string_lossy().into_owned()),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(
        environment.get("ASSISTANT_API_URL"),
        Some(&Some("http://127.0.0.1:3000".to_owned()))
    );
    assert_eq!(
        environment.get("ASSISTANT_API_TOKEN"),
        Some(&Some("temporary-game-credential".to_owned()))
    );
    assert!(!environment.contains_key("OPENAI_API_KEY"));
    assert!(!environment.contains_key("OPENROUTER_API_KEY"));
}

#[test]
fn empty_chat_has_a_prompt() {
    assert!(
        WorkspaceState::default()
            .content()
            .contains("Type a message")
    );
}

#[test]
fn command_hints_use_catalog_usage_and_are_bounded() {
    let all = command_hints("/").expect("slash should show commands");
    assert_eq!(all.specs.len(), super::MAX_COMMAND_HINTS);
    assert!(!all.argument_mode);

    let matching = command_hints("/model d").expect("prefix should match commands");
    assert_eq!(
        matching
            .specs
            .iter()
            .map(|spec| spec.usage)
            .collect::<Vec<_>>(),
        vec!["/model default <alias>", "/model disable <alias>"]
    );
    let arguments = command_hints("/model default ").expect("arguments should show usage");
    assert!(arguments.argument_mode);
    assert_eq!(arguments.specs[0].usage, "/model default <alias>");
    assert!(command_hints("ordinary text").is_none());
    assert!(command_hints("/not_a_command").is_none());
}

#[test]
fn hints_show_groups_first_then_the_actions_inside_one() {
    let usages = |input: &str| {
        command_hints(input)
            .unwrap()
            .specs
            .iter()
            .map(|spec| spec.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(usages("/mem"), vec!["memory"]);
    assert_eq!(
        usages("/re"),
        vec!["retry", "revert", "remember", "reminder", "reject"]
    );
    assert_eq!(
        usages("/routine action "),
        vec![
            "routine action show",
            "routine action approve",
            "routine action reject"
        ]
    );
    let model = command_hints("/model ").unwrap().labels();
    assert!(model.contains(&"/model browse".to_owned()));
    assert!(model.contains(&"/model use".to_owned()));
    assert_eq!(
        model.len(),
        model.iter().collect::<std::collections::HashSet<_>>().len(),
        "each action gets its own row: {model:?}"
    );
    assert_eq!(command_hints("/mem").unwrap().labels(), vec!["/memory"]);
    assert_eq!(
        command_hints("/memory show abc").unwrap().labels(),
        vec!["/memory show <id>"]
    );
    let routine = command_hints("/routine ").unwrap();
    assert!(!routine.argument_mode);
    assert!(routine.specs.iter().all(|spec| spec.group() == "routine"));
    let arguments = command_hints("/memory show abc").unwrap();
    assert!(arguments.argument_mode);
    assert_eq!(arguments.specs[0].usage, "/memory show <id>");
}

#[test]
fn argument_completion_scrolls_all_configured_values_and_fills_only_the_current_token() {
    let mut state = WorkspaceState::default();
    state.completions.source = Some(super::CompletionSource::Providers);
    state.completions.values = (0..10).map(|n| format!("Lab-{n}").into()).collect();
    state.input = "/model add   new-alias  la".into();
    for _ in 0..8 {
        assert!(state.move_argument(true));
    }
    assert!(state.complete_argument());
    assert_eq!(state.input, "/model add   new-alias  Lab-8 ");
    assert!(state.matching_arguments().is_empty());
    state.input = "/model browse ".into();
    assert!(state.move_argument(false));
    assert!(state.complete_argument());
    assert_eq!(state.input, "/model browse Lab-9 ");
}

#[test]
fn enter_fills_the_highlighted_suggestion_unless_the_input_already_matches_it() {
    let mut state = WorkspaceState::default();
    state.completions.source = Some(super::CompletionSource::Providers);
    state.completions.values = ["chatgpt", "groq"].map(|s| s.to_owned().into()).into();

    state.input = "/model browse ".into();
    assert!(
        state.accept_selected_suggestion(),
        "the first suggestion is the default"
    );
    assert_eq!(state.input, "/model browse chatgpt ");
    assert!(
        !state.accept_selected_suggestion(),
        "a second Enter submits the completed command"
    );

    state.input = "/model browse ".into();
    assert!(state.move_argument(true));
    assert!(state.accept_selected_suggestion());
    assert_eq!(state.input, "/model browse groq ");

    state.input = "/model browse gr".into();
    assert!(state.accept_selected_suggestion());
    assert_eq!(state.input, "/model browse groq ");
    state.input = "/model browse groq".into();
    assert!(
        !state.accept_selected_suggestion(),
        "an exact value submits"
    );
    state.input = "/model browse local-lab".into();
    assert!(!state.accept_selected_suggestion(), "no match submits");

    state.input = "/model d".into();
    assert!(state.accept_selected_suggestion());
    assert_eq!(state.input, "/model default ");
    state.input = "/model disable".into();
    assert!(
        !state.accept_selected_suggestion(),
        "a typed command name runs"
    );
    state.input = "/model default ".into();
    assert!(
        !state.accept_selected_suggestion(),
        "usage hints for arguments are not completions"
    );
    state.input = "hello there".into();
    assert!(!state.accept_selected_suggestion(), "chat messages submit");
}

#[test]
fn model_use_filters_cached_labels_and_inserts_the_source_specific_choice() {
    let mut state = WorkspaceState::default();
    state.input.push_str("/model use openrouter llama");
    state.completions.source = Some(super::CompletionSource::CachedModels("openrouter".into()));
    state.completions.values = vec![super::CompletionValue {
        value: "123456789abc".into(),
        label: Some("vendor/model (Llama Chat)".into()),
    }];
    assert!(state.complete_argument());
    assert_eq!(state.input, "/model use openrouter 123456789abc ");
    assert!(state.matching_arguments().is_empty());
    state.input = "/model use groq ".into();
    assert!(!state.complete_argument());
}

#[test]
fn alias_completion_does_not_offer_provider_names_or_complete_new_aliases() {
    let mut state = WorkspaceState::default();
    state.completions.source = Some(super::CompletionSource::ModelAliases);
    state.completions.values = ["Work", "Personal"].map(|s| s.to_owned().into()).into();
    for input in [
        "/model browse ",
        "/model use lab key ",
        "/model add ",
        "/model nope",
    ] {
        state.input = input.into();
        assert!(!state.complete_argument());
    }
    state.input = "/routine model routine-id p".into();
    assert!(state.complete_argument());
    assert_eq!(state.input, "/routine model routine-id Personal ");
}

#[test]
fn completed_setup_name_immediately_offers_configured_sources() {
    let mut state = WorkspaceState::default();
    state.input.push_str("/setup");
    state.completions.source = Some(super::CompletionSource::SetupTargets);
    state.completions.values = ["groq", "openrouter"].map(|s| s.to_owned().into()).into();
    assert_eq!(state.matching_arguments().len(), 2);
    assert!(state.move_argument(true));
    assert!(state.complete_argument());
    assert_eq!(state.input, "/setup openrouter ");
    assert!(super::argument_slot("/set").is_none());
    assert!(super::argument_slot("/model").is_none());
}

#[test]
fn setup_and_browse_return_through_the_read_only_command_path() {
    use crate::command::{CommandClass, ParsedInput, parse};
    for input in ["/setup", "/setup openrouter", "/model browse openrouter"] {
        let ParsedInput::Command(command) = parse(input) else {
            panic!("expected a command")
        };
        assert_eq!(command.class(), CommandClass::Read);
    }
}

#[tokio::test]
async fn private_key_input_bypasses_command_editor_and_history_and_can_be_cancelled() {
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    state.provider_prompt = Some(super::ProviderPrompt {
        source: "fixture".into(),
        key: String::new(),
    });
    for c in "fixture-key".chars() {
        super::handle_key(
            &client,
            &mut state,
            super::KeyEvent::new(super::KeyCode::Char(c), super::KeyModifiers::NONE),
        )
        .await
        .unwrap();
    }
    assert_eq!(state.provider_prompt.as_ref().unwrap().key, "fixture-key");
    assert!(state.input.is_empty() && state.input_history.is_empty() && state.chat.is_empty());
    super::handle_key(
        &client,
        &mut state,
        super::KeyEvent::new(super::KeyCode::Esc, super::KeyModifiers::NONE),
    )
    .await
    .unwrap();
    assert!(state.provider_prompt.is_none() && state.input_history.is_empty());
}

#[test]
fn command_hint_selection_wraps_and_tab_completes_names() {
    let mut state = WorkspaceState::default();
    state.input = "/model d".to_owned();
    state.select_previous_command_hint();
    assert_eq!(state.command_hint_index, 1);
    state.select_next_command_hint();
    assert_eq!(state.command_hint_index, 0);
    state.select_next_command_hint();
    assert!(state.complete_command_hint());
    assert_eq!(state.input, "/model disable ");

    state.input = "/model".to_owned();
    state.command_hint_index = 0;
    assert!(state.complete_command_hint());
    assert_eq!(state.input, "/model ", "a group opens its actions");
}

#[test]
fn input_history_walks_commands_and_restores_the_unfinished_draft() {
    let mut state = WorkspaceState::default();
    state.record_input("first message");
    state.record_input("/model");
    state.record_input("third message");
    state.input = "unfinished draft".to_owned();

    state.recall_previous_input();
    assert_eq!(state.input, "third message");
    state.recall_previous_input();
    assert_eq!(state.input, "/model");
    assert!(state.history_navigation_active());
    state.recall_previous_input();
    state.recall_previous_input();
    assert_eq!(state.input, "first message");

    state.recall_next_input();
    assert_eq!(state.input, "/model");
    state.recall_next_input();
    assert_eq!(state.input, "third message");
    state.recall_next_input();
    assert_eq!(state.input, "unfinished draft");
    assert!(!state.history_navigation_active());
}

#[test]
fn input_history_is_bounded_and_deduplicates_adjacent_submissions() {
    let mut state = WorkspaceState::default();
    for index in 0..super::MAX_INPUT_HISTORY + 2 {
        state.record_input(&format!("input {index}"));
    }
    state.record_input("input 101");

    assert_eq!(state.input_history.len(), super::MAX_INPUT_HISTORY);
    assert_eq!(state.input_history.first().unwrap(), "input 2");
    assert_eq!(state.input_history.last().unwrap(), "input 101");
}

#[test]
fn markdown_renderer_styles_common_chat_blocks() {
    let lines = render_markdown(
        "# Heading\n\nUse **bold**, *care*, and `code`.\n\n- first\n- second\n\n[site](https://example.com)",
        80,
    );
    let spans = lines
        .iter()
        .flat_map(|line| line.spans.iter())
        .collect::<Vec<_>>();

    assert!(spans.iter().any(|span| {
        span.content == "Heading"
            && span.style.fg == Some(Role::Heading1.color())
            && span.style.add_modifier.contains(Modifier::BOLD)
    }));
    assert!(spans.iter().any(|span| {
        span.content == "bold" && span.style.add_modifier.contains(Modifier::BOLD)
    }));
    assert!(spans.iter().any(|span| {
        span.content == "care" && span.style.add_modifier.contains(Modifier::ITALIC)
    }));
    assert!(
        spans
            .iter()
            .any(|span| { span.content == "code" && span.style.fg == Some(Role::Warning.color()) })
    );
    assert_eq!(
        spans
            .iter()
            .filter(|span| span.content.as_ref() == "• ")
            .count(),
        2
    );
    assert!(spans.iter().any(|span| {
        span.content == "site" && span.style.add_modifier.contains(Modifier::UNDERLINED)
    }));
    assert!(
        spans
            .iter()
            .any(|span| span.content.contains("https://example.com"))
    );
}

#[test]
fn approval_prompt_decides_only_the_displayed_request_and_resets_to_later() {
    use super::super::control::ControlApproval;
    let approvals = ["first", "second", "third", "fourth"].map(|id| ControlApproval {
        id: id.into(),
        text: format!("Review {id}"),
    });
    let mut state = WorkspaceState::default();
    state.input.push_str("unfinished draft");
    state.queue_approvals(&approvals);
    state.queue_approvals(&approvals);
    assert_eq!(state.approval_queue.len(), 4);
    assert_eq!(state.active_approval().unwrap().text, "Review first");
    assert_eq!(state.take_approval_decision(), None);
    state.approval_selection = 1;
    assert_eq!(
        state.take_approval_decision().as_deref(),
        Some("/approve second")
    );
    assert_eq!(state.approval_selection, 0);
    state.approval_selection = 2;
    assert_eq!(
        state.take_approval_decision().as_deref(),
        Some("/reject third")
    );
    state.clear_approval_prompts();
    assert!(state.active_approval().is_none());
    assert_eq!(state.input, "unfinished draft");
}

#[test]
fn a_transcript_page_replaces_the_chat() {
    use crate::conversation::{TranscriptMessage, TranscriptPage};
    let page = |id: &str, role: &str, text: &str| TranscriptPage {
        conversation_id: Some(id.into()),
        older: None,
        messages: vec![TranscriptMessage {
            id: format!("{id}-1"),
            sequence: 1,
            role: role.into(),
            content: text.into(),
        }],
    };
    let mut state = WorkspaceState::default();
    state.apply_transcript(page("first", "user", "Original question"));
    assert_eq!(state.chat[0].input.as_deref(), Some("Original question"));
    assert_eq!(state.chat[0].message_id.as_deref(), Some("first-1"));
    state.apply_transcript(page("second", "assistant", "Final **reply**"));
    assert_eq!(state.chat.len(), 1);
    assert_eq!(state.chat[0].format, super::ChatFormat::Markdown);
}

#[test]
fn scrolling_moves_a_workspace_panel_or_an_open_review() {
    let mut state = WorkspaceState::default();
    super::scroll_view(&mut state, 3);
    assert_eq!(state.scroll, 3);
    super::scroll_view(&mut state, -10);
    assert_eq!(state.scroll, 0);
    state.queue_approvals(&[super::super::control::ControlApproval {
        id: "test".into(),
        text: "Review".into(),
    }]);
    super::scroll_view(&mut state, 3);
    assert_eq!(state.approval_scroll, 3);
    assert_eq!(state.scroll, 0);
}

fn sent(id: &str, input: &str, reply: &str) -> ChatEntry {
    ChatEntry {
        message_id: Some(id.into()),
        ..ChatEntry::response(input.into(), reply.into(), super::ChatFormat::Markdown)
    }
}

#[test]
fn retrying_a_message_drops_what_followed_and_waits_in_its_place() {
    let mut state = WorkspaceState::default();
    state.chat = vec![sent("one", "first", "a"), sent("two", "second", "b")];
    assert!(
        state
            .message_action_command(0, super::MessageAction::Retry)
            .is_none(),
        "an answered message can't be retried"
    );
    state.chat[0].format = super::ChatFormat::Error;

    let (command, operation_id) = state
        .message_action_command(0, super::MessageAction::Retry)
        .unwrap();

    assert_eq!(command, "/retry one");
    assert_eq!(state.chat.len(), 1);
    assert_eq!(state.chat[0].format, super::ChatFormat::Pending);
    state.show_chat_turn(
        command,
        &operation_id,
        "new reply".into(),
        super::ChatFormat::Markdown,
    );
    assert_eq!(state.chat.len(), 1);
    assert_eq!(state.chat[0].input.as_deref(), Some("first"));
    assert_eq!(state.chat[0].message_id.as_deref(), Some("one"));
    assert_eq!(state.chat[0].response, "new reply");
}

#[test]
fn reverting_a_message_removes_it_and_what_followed_and_restores_its_text() {
    let mut state = WorkspaceState::default();
    state.chat = vec![sent("one", "first", "a"), sent("two", "second", "b")];

    let (command, _) = state
        .message_action_command(1, super::MessageAction::Revert)
        .unwrap();
    assert_eq!(command, "/revert two");
    assert_eq!(
        state.chat.len(),
        2,
        "nothing changes until the server agrees"
    );
    state.finish_revert("two", "Reverted.".into());

    assert_eq!(state.input, "second");
    assert_eq!(state.chat.len(), 2);
    assert_eq!(state.chat[0].input.as_deref(), Some("first"));
    assert_eq!(state.chat[1].response, "Reverted.");
    assert_eq!(state.chat[1].format, super::ChatFormat::Success);
}

#[test]
fn a_history_message_without_a_reply_after_it_went_unanswered() {
    let user = |id: &str| ChatEntry {
        message_id: Some(id.into()),
        ..ChatEntry::response(id.into(), String::new(), super::ChatFormat::Plain)
    };
    let reply = ChatEntry {
        input: None,
        ..ChatEntry::notice("reply")
    };
    let chat = vec![user("answered"), reply, user("failed"), user("last")];
    assert!(!super::went_unanswered(&chat, 0));
    assert!(super::went_unanswered(&chat, 2));
    assert!(super::went_unanswered(&chat, 3));
}

#[test]
fn messages_without_an_id_have_no_actions() {
    let mut state = WorkspaceState::default();
    state.chat = vec![ChatEntry::response(
        "/usage".into(),
        "Usage".into(),
        super::ChatFormat::Plain,
    )];
    assert!(
        state
            .message_action_command(0, super::MessageAction::Retry)
            .is_none()
    );
    assert!(super::rewind_candidates(&state.chat).is_empty());
}

#[test]
fn replies_update_their_own_turn_even_with_identical_inputs() {
    let mut state = WorkspaceState::default();
    for id in ["one", "two"] {
        state.show_chat_turn(
            "same message".into(),
            id,
            "Waiting for reply…".into(),
            super::ChatFormat::Pending,
        );
    }
    state.show_chat_turn(
        "same message".into(),
        "one",
        "first reply".into(),
        super::ChatFormat::Markdown,
    );
    assert_eq!(state.chat.len(), 2);
    assert_eq!(state.chat[0].response, "first reply");
    assert_eq!(state.chat[0].format, super::ChatFormat::Markdown);
    assert_eq!(state.chat[1].response, "Waiting for reply…");
}

#[tokio::test]
async fn submission_shows_message_before_request_finishes_and_retry_reuses_turn() {
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    state.start_command(&client, "hello".into(), "op-id".into(), Tab::Chat);
    assert_eq!(state.chat[0].input.as_deref(), Some("hello"));
    assert_eq!(state.chat[0].response, "Waiting for reply…");
    while !state.pending.as_ref().unwrap().is_finished() {
        tokio::task::yield_now().await;
    }
    super::finish_pending(&client, &mut state).await.unwrap();
    assert!(state.chat[0].response.contains("retry"));
    let retry = state.retry_operation_id.take().unwrap();
    let input = std::mem::take(&mut state.input);
    state.start_command(&client, input, retry, Tab::Chat);
    assert_eq!(state.chat.len(), 1);
    assert_eq!(state.chat[0].response, "Waiting for reply…");
}

#[test]
fn the_reply_being_written_shows_its_newest_words_above_the_composer() {
    let mut state = WorkspaceState::default();
    state.append_chat(ChatEntry::notice("already printed"));
    state.show_chat_turn(
        "question".into(),
        "op",
        format!("{}\n\nlatest words", "streamed words ".repeat(40)),
        super::ChatFormat::Markdown,
    );
    state.activity = Some(super::Activity {
        started: std::time::Instant::now(),
        verb: "Pondering",
    });
    let buffer = super::chat_view::draw_chat_for_test(&mut state, 36, 14);
    let rows = buffer
        .content
        .chunks(36)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>();
    let screen = rows.join("\n");
    assert!(
        !screen.contains("already printed"),
        "older messages scroll out of sight: {screen}"
    );
    assert!(screen.contains("latest words"), "{screen}");
    assert!(screen.contains("Pondering…"), "{screen}");
    assert!(rows.iter().any(|row| row.starts_with("╭")), "{screen}");
    assert!(
        rows.iter().any(|row| row.contains("› Type a message")),
        "{screen}"
    );
    assert!(rows.last().unwrap().contains("F2 workspace"), "{screen}");
    assert_eq!(buffer.area.height, 14);
}

#[test]
fn an_approval_waits_in_a_card_above_the_composer() {
    let mut state = WorkspaceState::default();
    state.queue_approvals(&[super::super::control::ControlApproval {
        id: "first".into(),
        text: "Create todo\nBuy milk".into(),
    }]);
    let buffer = super::chat_view::draw_chat_for_test(&mut state, 60, 20);
    let screen = buffer
        .content
        .chunks(60)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("Approval requested"), "{screen}");
    assert!(screen.contains("Buy milk"), "{screen}");
    assert!(screen.contains("a Approve"), "{screen}");
}

#[test]
fn chat_renders_markdown_only_for_assistant_responses() {
    let text = render_chat(
        &[
            ChatEntry::response(
                "show **literally**".to_owned(),
                "This is **styled**.".to_owned(),
                super::ChatFormat::Markdown,
            ),
            ChatEntry::response(
                "/command".to_owned(),
                "Keep **plain** markers.".to_owned(),
                super::ChatFormat::Plain,
            ),
        ],
        80,
    );

    assert!(
        text[0]
            .spans
            .iter()
            .any(|span| span.content.contains("**literally")
                && !span.style.add_modifier.contains(Modifier::BOLD))
    );
    assert!(text.iter().flat_map(|line| &line.spans).any(|span| {
        span.content == "styled" && span.style.add_modifier.contains(Modifier::BOLD)
    }));
    assert!(text.iter().flat_map(|line| &line.spans).any(|span| {
        span.content.contains("**plain**") && !span.style.add_modifier.contains(Modifier::BOLD)
    }));
}

#[test]
fn semantic_command_failures_are_visibly_errors() {
    let text = format_response(super::super::control::ExecuteControlResponse {
        mutation_performed: false,
        credential_prompt: None,
        model_choices: Vec::new(),
        window: None,
        ok: false,
        status: "conflict".to_owned(),
        text: "The selected item changed.".to_owned(),
        approvals: Vec::new(),
        artifact: None,
        message_id: None,
    });

    assert_eq!(text, "Error (conflict): The selected item changed.");
}

#[test]
fn today_selection_survives_refresh_and_bounds_single_line_content() {
    let mut state = WorkspaceState::default();
    state.tab = Tab::Today;
    state.today_date = "2026-09-26".to_owned();
    state.today_timezone = "UTC".to_owned();
    state.today_delivery_status = "active".to_owned();
    state.today_delivery_summary =
        "Scheduled Today delivery: active\nSchedule: daily at 08:00 UTC".to_owned();
    state.replace_today_items(vec![
        today_item("todo", "first"),
        today_item("approval", "second"),
    ]);
    state.select_next_today();
    state.replace_today_items(vec![
        today_item("approval", "second"),
        today_item("todo", "third"),
    ]);

    assert_eq!(state.selected_today().unwrap().id, "second");
    let dashboard = format_today(&state);
    assert!(
        dashboard
            .selected_text()
            .unwrap()
            .starts_with("[approval] pending | no time\n  ?second ")
    );
    let text = dashboard.text();
    assert!(text.contains("Scheduled Today delivery: active"));
    assert!(!text.contains("unsafe\nline"));
    assert!(!text.contains('\u{1b}'));
}

#[test]
fn today_shortcuts_emit_only_existing_shared_commands() {
    let todo = today_item("todo", "todo-id");
    let approval = today_item("approval", "approval-id");
    let action = today_item("routine_action", "action-id");
    let routine = today_item("routine", "routine-id");
    let project = today_item("project", "project-id");
    let reminder = today_item("reminder", "reminder-id");

    assert_eq!(
        today_operation_command(&todo, TodayOperation::Open).unwrap(),
        "/todo show todo-id"
    );
    assert_eq!(
        today_operation_command(&todo, TodayOperation::Primary).unwrap(),
        "/todo complete todo-id"
    );
    assert_eq!(
        today_operation_command(&approval, TodayOperation::Primary).unwrap(),
        "/approve approval-id"
    );
    assert_eq!(
        today_operation_command(&approval, TodayOperation::Secondary).unwrap(),
        "/reject approval-id"
    );
    assert_eq!(
        today_operation_command(&action, TodayOperation::Primary).unwrap(),
        "/routine action approve action-id"
    );
    assert_eq!(
        today_operation_command(&routine, TodayOperation::Open).unwrap(),
        "/routine show routine-id"
    );
    assert_eq!(
        today_operation_command(&project, TodayOperation::Open).unwrap(),
        "/project show project-id"
    );
    assert_eq!(
        today_operation_command(&reminder, TodayOperation::Primary).unwrap(),
        "/reminder cancel reminder-id confirm"
    );
    assert_eq!(
        today_operation_command(&reminder, TodayOperation::Secondary).unwrap(),
        "/reminder snooze reminder-id 1h"
    );
    assert!(today_operation_command(&routine, TodayOperation::Primary).is_err());
    assert_eq!(
        today_delivery_toggle_command("active").unwrap(),
        "/today delivery pause"
    );
    assert_eq!(
        today_delivery_toggle_command("paused").unwrap(),
        "/today delivery resume"
    );
    assert!(today_delivery_toggle_command("needs_attention").is_err());
    assert!(today_delivery_toggle_command("off").is_err());
}

#[test]
fn action_review_preserves_selection_and_formats_safe_metadata() {
    let mut state = WorkspaceState::default();
    state.tab = Tab::Actions;
    state.replace_actions(vec![
        action("first", "pending_decision"),
        action("second", "running"),
    ]);
    state.select_next_action();
    state.replace_actions(vec![
        action("second", "running"),
        action("third", "retry_wait"),
    ]);

    assert_eq!(state.selected_action().unwrap().id, "second");
    let dashboard = format_actions(&state);
    assert!(
        dashboard
            .selected_text()
            .unwrap()
            .starts_with("Review the quarterly plan\nrunning | internal_write")
    );
    let text = dashboard.text();
    assert!(text.contains("Created: Sep 24 2025 12:00 | Expires: Sep 25 2025 12:00"));
    assert!(!text.contains("second"));
    assert!(!text.contains("arguments"));
}

#[test]
fn action_shortcuts_emit_only_shared_pending_decision_commands() {
    let pending = action("action-id", "pending_decision");
    assert_eq!(
        action_decision_command(&pending, true).as_deref(),
        Some("/routine action approve action-id")
    );
    assert_eq!(
        action_decision_command(&pending, false).as_deref(),
        Some("/routine action reject action-id")
    );
    assert!(action_decision_command(&action("action-id", "running"), true).is_none());
}

#[test]
fn routine_runs_show_their_routine_and_status_but_no_output() {
    let run = RoutineRunControlItem {
        id: "run-id".to_owned(),
        routine_id: "routine-id".to_owned(),
        trigger: "manual".to_owned(),
        status: "queued".to_owned(),
        scheduled_for: "2026-09-25T12:00:00Z".to_owned(),
        created_at: "2026-09-25T12:00:00Z".to_owned(),
        terminal_at: None,
        attempt_count: 1,
        next_retry_at: None,
        failure_kind: None,
        model_request_count: 2,
        tool_call_count: 1,
        proposal_count: 1,
        delivery_status: Some("pending".to_owned()),
    };
    let text = format_routine_run(&run, Some("Check the news"));

    assert!(text.starts_with("Check the news | manual | queued"));
    assert!(text.contains("Finished: not yet"));
    assert!(text.contains("Model requests: 2 | Tool calls: 1 | Proposals: 1"));
    assert!(!text.contains("run-id"));
    assert!(format_routine_run(&run, None).starts_with("A routine | manual"));
    assert!(!text.contains("arguments"));
    assert!(!text.contains("result"));
}

#[test]
fn routine_dashboard_formats_health_without_content() {
    let text = format_routine_dashboard_item(&routine("routine-id", "active"));

    assert!(text.starts_with("Check the news | healthy | active"));
    assert!(!text.contains("routine-id"));
    assert!(text.contains("3 delivered, 1 failed, 4 total"));
    assert!(!text.contains("goal"));
    assert!(!text.contains("output"));
}

#[test]
fn routine_selection_survives_refresh_and_formats_the_selected_item() {
    let routine = |id: &str, status: &str| RoutineDashboardControlItem {
        goal: format!("Goal {id}"),
        ..routine(id, status)
    };
    let mut state = WorkspaceState::default();
    state.tab = Tab::Routines;
    state.replace_routines(vec![
        routine("first", "active"),
        routine("second", "paused"),
    ]);
    state.select_next_routine();
    state.replace_routines(vec![
        routine("second", "paused"),
        routine("third", "active"),
    ]);

    assert_eq!(state.selected_routine().unwrap().routine_id, "second");
    assert!(
        format_routines(&state)
            .selected_text()
            .unwrap()
            .starts_with("Goal second | healthy | paused")
    );
}

#[test]
fn routine_shortcuts_use_shared_commands_and_require_explicit_dst_resolution() {
    let active = routine("routine-id", "active");
    let paused = routine("routine-id", "paused");
    let attention = routine("routine-id", "needs_attention");

    assert_eq!(
        routine_operation_command(&active, RoutineOperation::Run).unwrap(),
        "/routine run routine-id"
    );
    assert_eq!(
        routine_operation_command(&active, RoutineOperation::Pause).unwrap(),
        "/routine pause routine-id"
    );
    assert_eq!(
        routine_operation_command(&paused, RoutineOperation::Resume).unwrap(),
        "/routine resume routine-id"
    );
    assert_eq!(
        routine_operation_command(&active, RoutineOperation::History).unwrap(),
        "/routine runs routine-id"
    );
    assert!(routine_operation_command(&attention, RoutineOperation::Resume).is_err());
    assert!(routine_operation_command(&active, RoutineOperation::Resume).is_err());
    assert!(routine_operation_command(&paused, RoutineOperation::Pause).is_err());
}

fn routine(id: &str, status: &str) -> RoutineDashboardControlItem {
    RoutineDashboardControlItem {
        routine_id: id.to_owned(),
        goal: "Check the news".to_owned(),
        routine_status: status.to_owned(),
        health: "healthy".to_owned(),
        next_run_at: Some("2026-09-26T12:00:00Z".to_owned()),
        latest_run_status: Some("delivered".to_owned()),
        recent_run_count: 4,
        recent_delivered_count: 3,
        recent_failed_count: 1,
        pending_action_count: 2,
    }
}

fn today_item(kind: &str, id: &str) -> TodayControlItem {
    TodayControlItem {
        kind: kind.to_owned(),
        section: "NEEDS ATTENTION".to_owned(),
        id: id.to_owned(),
        status: "pending".to_owned(),
        summary: format!("\u{1b}{id} {} unsafe\nline", "x".repeat(140)),
        when: None,
    }
}

fn action(id: &str, status: &str) -> RoutineActionControlItem {
    RoutineActionControlItem {
        id: id.to_owned(),
        tool_name: "update_todo".to_owned(),
        risk: "internal_write".to_owned(),
        summary: "Review the quarterly plan".to_owned(),
        status: status.to_owned(),
        attempt_count: 0,
        expires_at: "2025-09-25T12:00:00Z".to_owned(),
        created_at: "2025-09-24T12:00:00Z".to_owned(),
    }
}

#[test]
fn a_running_command_shows_a_spinner_a_verb_and_the_time_so_far() {
    let activity = super::Activity {
        started: std::time::Instant::now(),
        verb: "Pondering",
    };
    let elapsed = std::time::Duration::from_millis(4_200);
    let tool = super::live::ToolActivity {
        name: "list_todos".into(),
        ok: None,
        started: std::time::Instant::now(),
    };
    let line = super::activity_line(&activity, elapsed, Some(&tool));
    assert_eq!(
        line.spans.last().unwrap().style.fg,
        Some(super::theme::blend(Role::Border, Role::Text, 0.0)),
        "a new tool starts faint"
    );
    let text = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect::<String>();
    assert_eq!(
        text,
        format!(
            "{} Pondering… (4s) · list_todos",
            super::motion::spinner(elapsed)
        )
    );

    let mut state = WorkspaceState::default();
    assert!(!state.animating());
    state.activity = Some(activity);
    assert!(state.animating());
}

#[test]
fn a_paste_lands_at_the_cursor_with_its_lines_kept() {
    let mut state = WorkspaceState::default();
    state.set_input("note:  end".into());
    state.cursor_back = 4;
    state.paste("first\r\nsecond");
    assert_eq!(state.input, "note: first\nsecond end");
    assert_eq!(state.cursor_back, 4);
}

#[tokio::test]
async fn the_composer_edits_mid_line_and_takes_new_lines_before_sending() {
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    let press = |code, modifiers| KeyEvent::new(code, modifiers);
    for event in [
        press(KeyCode::Char('h'), KeyModifiers::NONE),
        press(KeyCode::Char('i'), KeyModifiers::NONE),
        press(KeyCode::Left, KeyModifiers::NONE),
        press(KeyCode::Char('e'), KeyModifiers::NONE),
        press(KeyCode::End, KeyModifiers::NONE),
        press(KeyCode::Enter, KeyModifiers::SHIFT),
        press(KeyCode::Char('x'), KeyModifiers::NONE),
        press(KeyCode::Char('j'), KeyModifiers::CONTROL),
        press(KeyCode::Char('y'), KeyModifiers::NONE),
    ] {
        super::handle_key(&client, &mut state, event).await.unwrap();
    }
    assert_eq!(state.input, "hei\nx\ny");

    // Up moves between the lines before it reaches history.
    state.record_input("earlier");
    state.set_input("hei\nx\ny".into());
    super::handle_key(&client, &mut state, key(KeyCode::Up))
        .await
        .unwrap();
    assert_eq!(state.input, "hei\nx\ny");
    super::handle_key(
        &client,
        &mut state,
        press(KeyCode::Char('w'), KeyModifiers::CONTROL),
    )
    .await
    .unwrap();
    assert_eq!(state.input, "hei\n\ny");
    super::handle_key(&client, &mut state, key(KeyCode::Up))
        .await
        .unwrap();
    super::handle_key(&client, &mut state, key(KeyCode::Up))
        .await
        .unwrap();
    assert_eq!(state.input, "earlier", "the first line recalls history");
}

#[test]
fn streamed_text_fills_the_waiting_turn_until_the_reply_arrives() {
    use super::ChatFormat;
    use crate::conversation::progress::TurnEvent;

    let mut state = WorkspaceState::default();
    state.show_chat_turn(
        "hi".into(),
        "op",
        "Waiting for reply…".into(),
        ChatFormat::Pending,
    );
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    state.live = Some(super::LiveReply::new(receiver));
    state.advance_frame();
    assert_eq!(state.chat[0].format, ChatFormat::Pending);

    sender
        .send(TurnEvent::Text {
            text: "Hello there".into(),
        })
        .unwrap();
    for _ in 0..10 {
        state.advance_frame();
    }
    assert_eq!(state.chat[0].response, "Hello there");
    assert_eq!(state.chat[0].format, ChatFormat::Markdown);
    assert!(!state.animating());
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test]
async fn esc_esc_opens_the_rewind_picker_and_r_retries_an_unanswered_message() {
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    state.chat = vec![sent("one", "first", "a"), sent("two", "second", "b")];
    state.chat[0].format = super::ChatFormat::Error;

    super::handle_key(&client, &mut state, key(KeyCode::Esc))
        .await
        .unwrap();
    assert_eq!(state.rewind, None);
    super::handle_key(&client, &mut state, key(KeyCode::Esc))
        .await
        .unwrap();
    assert_eq!(state.rewind, Some(0), "newest message first");

    super::handle_key(&client, &mut state, key(KeyCode::Char('r')))
        .await
        .unwrap();
    assert!(
        state.pending.is_none(),
        "an answered message can't be retried"
    );
    assert!(
        state
            .chat
            .last()
            .unwrap()
            .response
            .contains("Only an unanswered")
    );

    super::handle_key(&client, &mut state, key(KeyCode::Down))
        .await
        .unwrap();
    super::handle_key(&client, &mut state, key(KeyCode::Char('r')))
        .await
        .unwrap();
    assert_eq!(state.rewind, None);
    assert!(state.pending.is_some());
    assert_eq!(state.chat.len(), 1);
    assert_eq!(state.chat[0].format, super::ChatFormat::Pending);
    state.cancel_pending();
}

#[tokio::test]
async fn v_in_the_rewind_picker_reverts_and_a_double_esc_clears_a_draft_first() {
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    state.chat = vec![sent("one", "first", "a")];
    state.input = "draft".into();
    for _ in 0..2 {
        super::handle_key(&client, &mut state, key(KeyCode::Esc))
            .await
            .unwrap();
    }
    assert!(state.input.is_empty() && state.rewind.is_none());

    for _ in 0..2 {
        super::handle_key(&client, &mut state, key(KeyCode::Esc))
            .await
            .unwrap();
    }
    super::handle_key(&client, &mut state, key(KeyCode::Char('v')))
        .await
        .unwrap();
    assert!(state.pending.is_some());
    assert_eq!(
        state.chat.len(),
        1,
        "nothing changes until the server agrees"
    );
    state.cancel_pending();
}

#[tokio::test]
async fn f2_opens_the_workspace_and_esc_returns_to_the_chat() {
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    super::handle_key(&client, &mut state, key(KeyCode::F(2)))
        .await
        .unwrap();
    assert_eq!(state.tab, Tab::Today);
    assert_eq!(state.workspace_menu, Some(Tab::Today));
    super::handle_key(&client, &mut state, key(KeyCode::Down))
        .await
        .unwrap();
    super::handle_key(&client, &mut state, key(KeyCode::Enter))
        .await
        .unwrap();
    assert_eq!(state.tab, Tab::Today.next());
    super::handle_key(&client, &mut state, key(KeyCode::Esc))
        .await
        .unwrap();
    assert_eq!(state.tab, Tab::Chat);
    super::handle_key(&client, &mut state, key(KeyCode::F(2)))
        .await
        .unwrap();
    assert_eq!(
        state.tab,
        Tab::Today.next(),
        "F2 reopens the last workspace"
    );

    let detach = super::handle_key(
        &client,
        &mut state,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
    )
    .await
    .unwrap();
    assert_eq!(detach, Some(super::Exit::Detach));
}

#[test]
fn each_kind_of_turn_has_its_marker_and_wrapped_text_hangs_under_it() {
    let entries = vec![
        ChatEntry::response(
            "a message long enough to wrap".into(),
            "Reply".into(),
            super::ChatFormat::Markdown,
        ),
        ChatEntry::response(
            "/todo add".into(),
            "Added".into(),
            super::ChatFormat::Success,
        ),
        ChatEntry::response(
            "/usage".into(),
            "Tokens\nCost".into(),
            super::ChatFormat::Plain,
        ),
        ChatEntry::notice("Error: down"),
    ];
    let mut entries = entries;
    entries[3].format = super::ChatFormat::Error;
    let rows = render_chat(&entries, 20)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .filter(|row| !row.trim().is_empty())
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            "› a message long ",
            "  enough to wrap",
            "● Reply",
            "› /todo add",
            "✓ Added",
            "› /usage",
            "⎿ Tokens",
            "  Cost",
            "● Error: down",
        ]
    );
}

#[tokio::test]
async fn jump_to_bottom_by_click_or_ctrl_end_resumes_following_without_editing() {
    use super::{Click, MouseButton, MouseEvent, MouseEventKind, chat_view::draw_chat_for_test};
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    state.set_input("unfinished draft".into());
    state.cursor_back = 3;
    for n in 0..36 {
        state.append_chat(ChatEntry::notice(format!("note {n}")));
    }
    for width in [60, 18] {
        draw_chat_for_test(&mut state, width, 14);
        state.scroll_chat(-25);
        let buffer = draw_chat_for_test(&mut state, width, 14);
        let (rect, _) = state
            .hits
            .iter()
            .find(|(_, hit)| *hit == Click::JumpToBottom)
            .unwrap();
        let label = buffer
            .content
            .chunks(usize::from(width))
            .nth(usize::from(rect.y))
            .unwrap()
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert!(label.contains("Jump to bottom"));
        if width == 60 {
            assert!(label.contains("Ctrl+End"));
            super::handle_key(
                &client,
                &mut state,
                KeyEvent::new(KeyCode::End, KeyModifiers::CONTROL),
            )
            .await
            .unwrap();
        } else {
            let click = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.right() - 1,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            };
            super::handle_mouse(&client, &mut state, click)
                .await
                .unwrap();
        }
        state.append_chat(ChatEntry::notice("new reply"));
        draw_chat_for_test(&mut state, width, 14);
        assert_eq!(state.chat_scroll, 0);
        assert!(
            !state
                .hits
                .iter()
                .any(|(_, hit)| *hit == Click::JumpToBottom)
        );
        assert_eq!(state.input, "unfinished draft");
        assert_eq!(state.cursor_back, 3);
    }
}

#[tokio::test]
async fn page_keys_scroll_the_chat_a_screen_at_a_time() {
    let client =
        super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
    let mut state = WorkspaceState::default();
    for n in 0..30 {
        state.append_chat(ChatEntry::notice(format!("note {n}")));
    }
    super::chat_view::draw_chat_for_test(&mut state, 40, 16);
    assert_eq!(state.chat_page, 12);
    super::handle_key(&client, &mut state, key(KeyCode::PageUp))
        .await
        .unwrap();
    assert_eq!(state.chat_scroll, 10);
    super::handle_key(&client, &mut state, key(KeyCode::PageDown))
        .await
        .unwrap();
    assert_eq!(state.chat_scroll, 0);
}

/// How long one frame of a long conversation takes to draw while typing. Timing only, so it is
/// ignored by default: `cargo test --lib frame_time -- --ignored --nocapture` (add `--release` to
/// compare with an optimised build).
#[test]
#[ignore = "prints a timing"]
fn frame_time() {
    let mut state = WorkspaceState::default();
    for turn in 0..150 {
        let reply = if turn % 3 == 0 {
            format!(
                "Here is turn {turn}, with **some** markdown:\n\n```rust\nfn turn_{turn}() -> u32 {{\n    let total = (0..{turn}).sum();\n    total\n}}\n```\n\n- one point\n- another point"
            )
        } else {
            format!("A plain reply for turn {turn}. ").repeat(8)
        };
        state.chat.push(ChatEntry::response(
            format!("Question number {turn}, asked in a sentence or two."),
            reply,
            super::ChatFormat::Markdown,
        ));
    }
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
    // The first frame renders every entry into the cache, as on startup.
    terminal
        .draw(|frame| super::draw::draw_screen(frame, &mut state))
        .unwrap();
    let mut frames: Vec<std::time::Duration> = (0..50)
        .map(|_| {
            state.input.push('a');
            let started = std::time::Instant::now();
            terminal
                .draw(|frame| super::draw::draw_screen(frame, &mut state))
                .unwrap();
            started.elapsed()
        })
        .collect();
    frames.sort();
    println!(
        "frame while typing, 300-message conversation at 160x50: median {:.2} ms, slowest {:.2} ms",
        frames[frames.len() / 2].as_secs_f64() * 1e3,
        frames[frames.len() - 1].as_secs_f64() * 1e3
    );
}
