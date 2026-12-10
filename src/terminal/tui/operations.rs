use super::*;

pub(super) async fn finish_pending(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
) -> Result<(), TuiError> {
    if !state
        .pending
        .as_ref()
        .is_some_and(|task| task.is_finished())
    {
        return Ok(());
    }
    let (input, operation_id, destination, response) =
        state.pending.take().expect("pending task exists").await?;
    state.busy = false;
    state.activity = None;
    state.live = None;
    apply_response(client, state, input, operation_id, destination, response).await;
    Ok(())
}

/// Shows what a command returned: a window to browse, a notice on a workspace tab, or the
/// turn's reply in the chat.
pub(super) async fn apply_response(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    input: String,
    operation_id: String,
    destination: Tab,
    response: Result<
        crate::terminal::control::ExecuteControlResponse,
        crate::terminal::control::LocalControlError,
    >,
) {
    let rewind = match crate::command::parse(&input) {
        crate::command::ParsedInput::Command(crate::command::Command::Conversation(command)) => {
            Some(command)
        }
        _ => None,
    };
    let retrying = matches!(
        rewind,
        Some(crate::conversation::commands::ConversationCommand::Retry { .. })
    );
    let mut message_id = None;
    let mut reverted = None;
    state.approval_count = client.approval_count().await.ok();
    state.status = client.status().await.unwrap_or_default();
    if destination == Tab::Chat
        && let Ok(response) = &response
        && response.ok
        && let Some(window) = &response.window
    {
        state.queue_approvals(&response.approvals);
        state.windows.open(window.as_ref().clone());
        return;
    }
    let (text, format) = match response {
        Ok(mut response) => {
            message_id = response.message_id.take();
            if response.ok
                && let Some(crate::conversation::commands::ConversationCommand::Revert {
                    message_id,
                }) = &rewind
            {
                reverted = Some(message_id.clone());
            }
            if response.ok {
                use crate::command::{Command, ParsedInput, parse};
                if matches!(
                    parse(&input),
                    ParsedInput::Command(
                        Command::Conversation(
                            crate::conversation::commands::ConversationCommand::New
                        ) | Command::Conversation(
                            crate::conversation::commands::ConversationCommand::Open { .. }
                        ) | Command::Conversation(
                            crate::conversation::commands::ConversationCommand::Delete { .. }
                        )
                    )
                ) {
                    state.chat.clear();
                    state.clear_approval_prompts();
                    state.reload_transcript(client).await;
                }
                state.queue_approvals(&response.approvals);
            }
            if let Some(source) = response.credential_prompt.take() {
                state.provider_prompt = Some(ProviderPrompt {
                    source,
                    key: String::new(),
                });
            }
            state.model_choices = std::mem::take(&mut response.model_choices);
            state.model_index = 0;
            let format = if !response.ok {
                ChatFormat::Error
            } else if destination == Tab::Chat && (retrying || !input.trim_start().starts_with('/'))
            {
                ChatFormat::Markdown
            } else if response.mutation_performed
                && response.text.lines().count() == 1
                && response.approvals.is_empty()
                && response.artifact.is_none()
            {
                ChatFormat::Success
            } else {
                ChatFormat::Plain
            };
            let mut text = format_response(response);
            if format == ChatFormat::Error && (retrying || message_id.is_some()) {
                text.push_str("\nClick your message to retry.");
            }
            (text, format)
        }
        Err(error) => {
            if destination == Tab::Chat {
                state.input.clone_from(&input);
                state.retry_operation_id = Some(operation_id.clone());
                (
                    format!("Error: {error}\nPress Enter to retry this exact operation."),
                    ChatFormat::Error,
                )
            } else {
                (
                    format!("Error: {error}\nRefresh this view before retrying."),
                    ChatFormat::Error,
                )
            }
        }
    };
    if destination == Tab::Actions {
        state.action_notice = Some(text);
        refresh_actions(client, state).await;
    } else if destination == Tab::Routines {
        state.routine_notice = Some(text);
        refresh_routines(client, state).await;
    } else if destination == Tab::Today {
        state.today_notice = Some(text);
        refresh_today(client, state).await;
    } else if let Some(reverted) = reverted {
        state.finish_revert(&reverted, text);
        state.tab = Tab::Chat;
    } else {
        state.show_chat_turn(input, &operation_id, text, format);
        if let Some(message_id) = message_id
            && let Some(entry) = state
                .chat
                .iter_mut()
                .rev()
                .find(|entry| entry.operation_id.as_deref() == Some(&operation_id))
        {
            entry.message_id = Some(message_id);
        }
        state.tab = Tab::Chat;
    }
    state.scroll = 0;
}

pub(super) fn start_action_decision(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    approve: bool,
) {
    if state.pending.is_some() {
        return;
    }
    let Some(action) = state.selected_action() else {
        state.action_notice = Some("No routine action is selected.".to_owned());
        return;
    };
    let Some(command) = action_decision_command(action, approve) else {
        state.action_notice = Some("Only actions awaiting a decision can be changed.".to_owned());
        return;
    };
    let action_id = action.id.clone();
    state.action_notice = Some(format!(
        "{} action {}...",
        if approve { "Approving" } else { "Rejecting" },
        action_id
    ));
    state.start_command(
        client,
        command,
        uuid::Uuid::new_v4().to_string(),
        Tab::Actions,
    );
}

pub(super) fn action_decision_command(
    action: &RoutineActionControlItem,
    approve: bool,
) -> Option<String> {
    (action.status == "pending_decision").then(|| {
        format!(
            "/routine action {} {}",
            if approve { "approve" } else { "reject" },
            action.id
        )
    })
}

#[derive(Clone, Copy)]
pub(super) enum RoutineOperation {
    Run,
    Pause,
    Resume,
    History,
}

impl RoutineOperation {
    pub(super) const fn progress(self) -> &'static str {
        match self {
            Self::Run => "Queuing a run for",
            Self::Pause => "Pausing",
            Self::Resume => "Resuming",
            Self::History => "Loading history for",
        }
    }
}

pub(super) fn start_routine_operation(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    operation: RoutineOperation,
) {
    if state.pending.is_some() {
        return;
    }
    let Some(routine) = state.selected_routine() else {
        state.routine_notice = Some("No routine is selected.".to_owned());
        return;
    };
    let command = match routine_operation_command(routine, operation) {
        Ok(command) => command,
        Err(message) => {
            state.routine_notice = Some(message.to_owned());
            return;
        }
    };
    let routine_id = routine.routine_id.clone();
    state.routine_notice = Some(format!("{} {}...", operation.progress(), routine_id));
    state.start_command(
        client,
        command,
        uuid::Uuid::new_v4().to_string(),
        Tab::Routines,
    );
}

pub(super) fn routine_operation_command(
    routine: &RoutineDashboardControlItem,
    operation: RoutineOperation,
) -> Result<String, &'static str> {
    match operation {
        RoutineOperation::Run => Ok(format!("/routine run {}", routine.routine_id)),
        RoutineOperation::Pause if routine.routine_status != "paused" => {
            Ok(format!("/routine pause {}", routine.routine_id))
        }
        RoutineOperation::Pause => Err("The selected routine is already paused."),
        RoutineOperation::Resume if routine.routine_status == "paused" => {
            Ok(format!("/routine resume {}", routine.routine_id))
        }
        RoutineOperation::Resume if routine.routine_status == "needs_attention" => Err(
            "This routine needs an explicit DST choice. Use /routine resume <routine-id> earlier, later, or skip.",
        ),
        RoutineOperation::Resume => Err("Only paused routines can be resumed."),
        RoutineOperation::History => Ok(format!("/routine runs {}", routine.routine_id)),
    }
}

#[derive(Clone, Copy)]
pub(super) enum TodayOperation {
    Open,
    Primary,
    Secondary,
}

pub(super) fn start_today_operation(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    operation: TodayOperation,
) {
    if state.pending.is_some() {
        return;
    }
    let Some(item) = state.selected_today() else {
        state.today_notice = Some("No Today item is selected.".to_owned());
        return;
    };
    let command = match today_operation_command(item, operation) {
        Ok(command) => command,
        Err(message) => {
            state.today_notice = Some(message.to_owned());
            return;
        }
    };
    state.today_notice = Some(format!("Working on {} {}...", item.kind, item.id));
    state.start_command(
        client,
        command,
        uuid::Uuid::new_v4().to_string(),
        Tab::Today,
    );
}

pub(super) fn today_operation_command(
    item: &TodayControlItem,
    operation: TodayOperation,
) -> Result<String, &'static str> {
    match (item.kind.as_str(), operation) {
        ("todo" | "completed_todo", TodayOperation::Open) => Ok(format!("/todo show {}", item.id)),
        ("routine_action", TodayOperation::Open) => Ok(format!("/routine action show {}", item.id)),
        ("routine", TodayOperation::Open) => Ok(format!("/routine show {}", item.id)),
        ("project", TodayOperation::Open) => Ok(format!("/project show {}", item.id)),
        ("todo", TodayOperation::Primary) => Ok(format!("/todo complete {}", item.id)),
        ("reminder", TodayOperation::Primary) => {
            Ok(format!("/reminder cancel {} confirm", item.id))
        }
        ("reminder", TodayOperation::Secondary) => Ok(format!("/reminder snooze {} 1h", item.id)),
        ("approval", TodayOperation::Primary) => Ok(format!("/approve {}", item.id)),
        ("approval", TodayOperation::Secondary) => Ok(format!("/reject {}", item.id)),
        ("routine_action", TodayOperation::Primary) => {
            Ok(format!("/routine action approve {}", item.id))
        }
        ("routine_action", TodayOperation::Secondary) => {
            Ok(format!("/routine action reject {}", item.id))
        }
        ("approval", TodayOperation::Open) => {
            Err("The approval summary is already shown. Use F6 to approve or F7 to reject it.")
        }
        ("reminder", TodayOperation::Open) => {
            Err("Reminder details are already shown in the Today view.")
        }
        (_, TodayOperation::Open) => Err("The selected item has no detail view."),
        (_, TodayOperation::Primary) => Err("The selected item has no primary action."),
        (_, TodayOperation::Secondary) => Err("The selected item cannot be rejected."),
    }
}

pub(super) fn start_today_delivery_toggle(client: &LocalControlClient, state: &mut WorkspaceState) {
    if state.pending.is_some() {
        return;
    }
    let command = match today_delivery_toggle_command(&state.today_delivery_status) {
        Ok(command) => command,
        Err(message) => {
            state.today_notice = Some(message.to_owned());
            return;
        }
    };
    state.today_notice = Some(format!(
        "{} scheduled Today delivery...",
        if state.today_delivery_status == "active" {
            "Pausing"
        } else {
            "Resuming"
        }
    ));
    state.start_command(
        client,
        command.to_owned(),
        uuid::Uuid::new_v4().to_string(),
        Tab::Today,
    );
}

pub(super) fn today_delivery_toggle_command(status: &str) -> Result<&'static str, &'static str> {
    match status {
        "active" => Ok("/today delivery pause"),
        "paused" => Ok("/today delivery resume"),
        "needs_attention" => Err(
            "Scheduled delivery needs an explicit DST choice. Use /today delivery resume earlier, later, or skip.",
        ),
        _ => Err(
            "Scheduled delivery is off. Use /today delivery set daily <HH:MM> or set weekly <days> <HH:MM>.",
        ),
    }
}

pub(super) fn format_response(
    response: crate::terminal::control::ExecuteControlResponse,
) -> String {
    let mut text = if response.ok {
        response.text
    } else {
        format!("Error ({}): {}", response.status, response.text)
    };
    for approval in response.approvals {
        text.push_str(&format!("\n\nApproval {}\n{}", approval.id, approval.text));
    }
    if let Some(artifact) = response.artifact {
        let artifact = crate::http::v1::Artifact {
            file_name: artifact.file_name,
            media_type: artifact.media_type,
            size_bytes: artifact.size_bytes,
            data_base64: artifact.data_base64,
        };
        match crate::cli::write_artifact(&artifact, None, false) {
            Ok(path) => text.push_str(&format!("\n\nArtifact: {}", path.display())),
            Err(error) => text.push_str(&format!("\n\nArtifact was not saved: {error}")),
        }
    }
    text
}
