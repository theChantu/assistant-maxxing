use super::*;

use crate::terminal::control::{
    ExecuteControlResponse, RoutineActionsControlResponse, RoutineDashboardControlResponse,
    TodayControlResponse,
};

/// What a tab shows, fetched without touching the workspace so the event loop can fetch in the
/// background and apply the result when it arrives.
pub(super) enum TabData {
    Chat,
    Panel(String),
    Approvals(Result<ExecuteControlResponse, String>),
    Today(Result<TodayControlResponse, String>),
    Actions(Result<RoutineActionsControlResponse, String>),
    Routines(Result<RoutineDashboardControlResponse, String>),
}

pub(super) async fn refresh_current(client: &LocalControlClient, state: &mut WorkspaceState) {
    state.busy = true;
    let data = fetch_tab(client, state.tab).await;
    apply_tab(state, state.tab, data);
    state.busy = false;
}

pub(super) async fn fetch_tab(client: &LocalControlClient, tab: Tab) -> TabData {
    let failed = |error: LocalControlError| format!("Error: {error}");
    match tab {
        Tab::Chat => TabData::Chat,
        Tab::Today => TabData::Today(client.today().await.map_err(failed)),
        Tab::Todos => TabData::Panel(command_text(client, "/todo all any any").await),
        Tab::Projects => TabData::Panel(command_text(client, "/project review").await),
        Tab::Schedule => {
            let calendar = command_text(client, "/calendar agenda 7").await;
            let reminders = command_text(client, "/reminder all").await;
            let automations = command_text(client, "/automation all").await;
            TabData::Panel(format!(
                "CALENDAR\n\n{calendar}\n\nREMINDERS\n\n{reminders}\n\nAUTOMATIONS\n\n{automations}"
            ))
        }
        Tab::Approvals => TabData::Approvals(client.execute("/approval").await.map_err(failed)),
        Tab::Actions => TabData::Actions(client.routine_actions().await.map_err(failed)),
        Tab::Routines => TabData::Routines(client.routine_dashboard().await.map_err(failed)),
        Tab::Inbox => TabData::Panel(inbox_text(client).await),
        Tab::Memory => TabData::Panel(command_text(client, "/memory all").await),
        Tab::Status => {
            let models = command_text(client, "/model").await;
            let proactive = command_text(client, "/proactive show").await;
            TabData::Panel(format!("MODELS\n\n{models}\n\nPROACTIVE\n\n{proactive}"))
        }
    }
}

pub(super) fn apply_tab(state: &mut WorkspaceState, tab: Tab, data: TabData) {
    match data {
        TabData::Chat => {}
        TabData::Panel(content) => state.panels[tab.index()] = content,
        TabData::Approvals(response) => {
            state.panels[tab.index()] = match response {
                Ok(response) => {
                    state.clear_approval_prompts();
                    if response.ok {
                        state.queue_approvals(&response.approvals);
                    }
                    format_response(response)
                }
                Err(error) => error,
            }
        }
        TabData::Today(response) => apply_today(state, response),
        TabData::Actions(response) => apply_actions(state, response),
        TabData::Routines(response) => apply_routines(state, response),
    }
}

pub(super) async fn refresh_actions(client: &LocalControlClient, state: &mut WorkspaceState) {
    let response = client.routine_actions().await;
    apply_actions(state, response.map_err(|error| format!("Error: {error}")));
}

fn apply_actions(
    state: &mut WorkspaceState,
    response: Result<RoutineActionsControlResponse, String>,
) {
    match response {
        Ok(response) if response.error.is_none() => {
            state.action_error = None;
            state.replace_actions(response.items);
        }
        Ok(response) => {
            state.actions.clear();
            state.selected_action = 0;
            state.action_error = response.error;
        }
        Err(error) => {
            state.actions.clear();
            state.selected_action = 0;
            state.action_error = Some(error);
        }
    }
}

pub(super) async fn refresh_routines(client: &LocalControlClient, state: &mut WorkspaceState) {
    let response = client.routine_dashboard().await;
    apply_routines(state, response.map_err(|error| format!("Error: {error}")));
}

fn apply_routines(
    state: &mut WorkspaceState,
    response: Result<RoutineDashboardControlResponse, String>,
) {
    match response {
        Ok(response) if response.error.is_none() => {
            state.routine_error = None;
            state.replace_routines(response.routines);
            state.routine_runs = response.recent_runs;
        }
        Ok(response) => {
            state.routines.clear();
            state.routine_runs.clear();
            state.selected_routine = 0;
            state.routine_error = response.error;
        }
        Err(error) => {
            state.routines.clear();
            state.routine_runs.clear();
            state.selected_routine = 0;
            state.routine_error = Some(error);
        }
    }
}

pub(super) async fn refresh_today(client: &LocalControlClient, state: &mut WorkspaceState) {
    let response = client.today().await;
    apply_today(state, response.map_err(|error| format!("Error: {error}")));
}

fn apply_today(state: &mut WorkspaceState, response: Result<TodayControlResponse, String>) {
    match response {
        Ok(response) if response.error.is_none() => {
            state.today_error = None;
            state.today_date = response.local_date;
            state.today_timezone = response.timezone;
            state.today_delivery_status = response.delivery_status;
            state.today_delivery_summary = response.delivery_summary;
            state.replace_today_items(response.items);
        }
        Ok(response) => {
            state.today_items.clear();
            state.selected_today = 0;
            state.today_delivery_status = "off".to_owned();
            state.today_delivery_summary.clear();
            state.today_error = response.error;
        }
        Err(error) => {
            state.today_items.clear();
            state.selected_today = 0;
            state.today_delivery_status = "off".to_owned();
            state.today_delivery_summary.clear();
            state.today_error = Some(error);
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
