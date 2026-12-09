use super::*;

pub(super) async fn refresh_current(client: &LocalControlClient, state: &mut WorkspaceState) {
    state.busy = true;
    let content = match state.tab {
        Tab::Chat => None,
        Tab::Today => {
            refresh_today(client, state).await;
            None
        }
        Tab::Todos => Some(command_text(client, "/todo all any any").await),
        Tab::Projects => Some(command_text(client, "/project review").await),
        Tab::Schedule => {
            let calendar = command_text(client, "/calendar agenda 7").await;
            let reminders = command_text(client, "/reminder all").await;
            let automations = command_text(client, "/automation all").await;
            Some(format!(
                "CALENDAR\n\n{calendar}\n\nREMINDERS\n\n{reminders}\n\nAUTOMATIONS\n\n{automations}"
            ))
        }
        Tab::Approvals => Some(match client.execute("/approval").await {
            Ok(response) => {
                state.clear_approval_prompts();
                if response.ok {
                    state.queue_approvals(&response.approvals);
                }
                format_response(response)
            }
            Err(error) => format!("Error: {error}"),
        }),
        Tab::Actions => {
            refresh_actions(client, state).await;
            None
        }
        Tab::Routines => {
            refresh_routines(client, state).await;
            None
        }
        Tab::Inbox => Some(inbox_text(client).await),
        Tab::Memory => Some(command_text(client, "/memory all").await),
        Tab::Status => {
            let models = command_text(client, "/model").await;
            let proactive = command_text(client, "/proactive show").await;
            Some(format!("MODELS\n\n{models}\n\nPROACTIVE\n\n{proactive}"))
        }
    };
    if let Some(content) = content {
        state.panels[state.tab.index()] = content;
    }
    state.busy = false;
}

pub(super) async fn refresh_actions(client: &LocalControlClient, state: &mut WorkspaceState) {
    match client.routine_actions().await {
        Ok(response) => {
            if let Some(error) = response.error {
                state.actions.clear();
                state.selected_action = 0;
                state.action_error = Some(error);
            } else {
                state.action_error = None;
                state.replace_actions(response.items);
            }
        }
        Err(error) => {
            state.actions.clear();
            state.selected_action = 0;
            state.action_error = Some(format!("Error: {error}"));
        }
    }
}

pub(super) async fn command_text(client: &LocalControlClient, command: &str) -> String {
    client
        .execute(command)
        .await
        .map(|response| response.text)
        .unwrap_or_else(|error| format!("Error: {error}"))
}

pub(super) async fn inbox_text(client: &LocalControlClient) -> String {
    match client.inbox().await {
        Ok(response) => {
            if let Some(error) = response.error {
                return error;
            }
            if response.items.is_empty() {
                return "No terminal notifications.".to_owned();
            }
            response
                .items
                .iter()
                .map(format_inbox_item)
                .collect::<Vec<_>>()
                .join("\n\n")
        }
        Err(error) => format!("Error: {error}"),
    }
}

pub(super) async fn refresh_today(client: &LocalControlClient, state: &mut WorkspaceState) {
    match client.today().await {
        Ok(response) => {
            if let Some(error) = response.error {
                state.today_items.clear();
                state.selected_today = 0;
                state.today_delivery_status = "off".to_owned();
                state.today_delivery_summary.clear();
                state.today_error = Some(error);
            } else {
                state.today_error = None;
                state.today_date = response.local_date;
                state.today_timezone = response.timezone;
                state.today_delivery_status = response.delivery_status;
                state.today_delivery_summary = response.delivery_summary;
                state.replace_today_items(response.items);
            }
        }
        Err(error) => {
            state.today_items.clear();
            state.selected_today = 0;
            state.today_delivery_status = "off".to_owned();
            state.today_delivery_summary.clear();
            state.today_error = Some(format!("Error: {error}"));
        }
    }
}
