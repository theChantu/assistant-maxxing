use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use chrono_tz::Tz;
use thiserror::Error;

use crate::{
    automation::{
        AgentActionSummary, AgentRoutineDashboardItem, AgentRoutineHealth, AutomationError,
    },
    calendar::{CalendarAgenda, CalendarError},
    conversation::{ApprovalSummary, ConversationError},
    identity::UserId,
    project::{ProjectError, ProjectReviewItem},
    reminder::{Reminder, store::StoreError as ReminderStoreError},
    todo::{CompletedTodo, Todo, TodoError, TodoPriority},
    transport::DeliveryTarget,
};

pub(crate) const TODAY_SOURCE_LIMIT: u32 = 100;

pub(crate) enum TodayAttention {
    Approval(ApprovalSummary),
    RoutineAction(AgentActionSummary),
    Routine(AgentRoutineDashboardItem),
}

pub(crate) struct TodaySnapshot {
    pub(crate) local_date: NaiveDate,
    pub(crate) timezone: Tz,
    pub(crate) attention: Vec<TodayAttention>,
    pub(crate) overdue: Vec<Todo>,
    pub(crate) due_today: Vec<Todo>,
    pub(crate) focus: Vec<Todo>,
    pub(crate) reminders: Vec<Reminder>,
    pub(crate) completed: Vec<CompletedTodo>,
    pub(crate) projects: Vec<ProjectReviewItem>,
    pub(crate) calendar: CalendarAgenda,
}

pub(crate) struct TodaySources {
    pub(crate) todos: Vec<Todo>,
    pub(crate) completed: Vec<CompletedTodo>,
    pub(crate) reminders: Vec<Reminder>,
    pub(crate) approvals: Vec<ApprovalSummary>,
    pub(crate) routine_actions: Vec<AgentActionSummary>,
    pub(crate) routines: Vec<AgentRoutineDashboardItem>,
    pub(crate) projects: Vec<ProjectReviewItem>,
    pub(crate) calendar: CalendarAgenda,
}

#[derive(Clone)]
pub(crate) struct TodayDeliveryOccurrence {
    pub(crate) occurrence_id: String,
    pub(crate) user_id: UserId,
    pub(crate) delivery_target: DeliveryTarget,
}

impl std::fmt::Debug for TodayDeliveryOccurrence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TodayDeliveryOccurrence")
            .field("occurrence_id", &self.occurrence_id)
            .field("user_id", &self.user_id)
            .field("delivery_target", &"[REDACTED]")
            .finish()
    }
}

impl TodaySnapshot {
    pub(crate) fn build(sources: TodaySources, timezone: Tz, now: DateTime<Utc>) -> Self {
        let local_date = now.with_timezone(&timezone).date_naive();
        let mut overdue = Vec::new();
        let mut due_today = Vec::new();
        let mut focus = Vec::new();
        for todo in sources.todos {
            if todo.due_at.is_some_and(|due| due < now) {
                overdue.push(todo);
            } else if todo
                .due_at
                .is_some_and(|due| due.with_timezone(&timezone).date_naive() == local_date)
            {
                due_today.push(todo);
            } else if todo.priority == TodoPriority::High && todo.due_at.is_none() {
                focus.push(todo);
            }
        }
        let horizon = now + TimeDelta::hours(24);
        let reminders = sources
            .reminders
            .into_iter()
            .filter(|reminder| reminder.due_at <= horizon)
            .collect();
        let completed = sources
            .completed
            .into_iter()
            .filter(|completed| {
                completed.completed_at.with_timezone(&timezone).date_naive() == local_date
            })
            .collect();
        let mut attention = sources
            .approvals
            .into_iter()
            .map(TodayAttention::Approval)
            .collect::<Vec<_>>();
        attention.extend(
            sources
                .routine_actions
                .into_iter()
                .filter(|action| action.status == "pending_decision")
                .map(TodayAttention::RoutineAction),
        );
        attention.extend(
            sources
                .routines
                .into_iter()
                .filter(|routine| {
                    matches!(
                        routine.health,
                        AgentRoutineHealth::Degraded | AgentRoutineHealth::NeedsAttention
                    )
                })
                .map(TodayAttention::Routine),
        );
        Self {
            local_date,
            timezone,
            attention,
            overdue,
            due_today,
            focus,
            reminders,
            completed,
            projects: sources.projects,
            calendar: sources.calendar,
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum TodayError {
    #[error(transparent)]
    Todo(#[from] TodoError),
    #[error(transparent)]
    Reminder(#[from] ReminderStoreError),
    #[error(transparent)]
    Conversation(#[from] ConversationError),
    #[error(transparent)]
    Automation(#[from] AutomationError),
    #[error(transparent)]
    Project(#[from] ProjectError),
    #[error(transparent)]
    Calendar(#[from] CalendarError),
}
