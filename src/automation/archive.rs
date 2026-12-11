//! The automation part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::{collections::HashMap, fmt};

use chrono_tz::Tz;
use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::user_data::{
    UserDataError, ensure_bounded, limit_value, valid_local_date, valid_local_time, valid_text,
    valid_transport,
};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "automations";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedAutomation>, UserDataError> {
    let automations = AutomationRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT automations.id AS archive_id, revision, content, delivery_transport, timezone,
            recurrence_kind, local_time, weekdays_mask, status, next_local_date,
            next_run_at_unix, attention_local_date, attention_reason,
            automations.created_at_unix, updated_at_unix, paused_at_unix, cancelled_at_unix,
            CASE
                WHEN today_deliveries.automation_id IS NOT NULL THEN 'today'
                WHEN agent_routines.automation_id IS NOT NULL THEN 'routine'
                ELSE 'notification'
            END AS kind,
            agent_routines.model_alias AS agent_model_alias,
            agent_routines.action_policy AS agent_action_policy,
            agent_routines.action_scope AS agent_action_scope,
            agent_routines.skill_name AS agent_skill_name,
            agent_routines.skill_revision AS agent_skill_revision
        FROM automations
        LEFT JOIN agent_routines ON agent_routines.automation_id = automations.id
            AND agent_routines.user_id = automations.user_id
        LEFT JOIN today_deliveries ON today_deliveries.automation_id = automations.id
            AND today_deliveries.user_id = automations.user_id
        WHERE automations.user_id = ?
        ORDER BY automations.created_at_unix, automations.id LIMIT ?
        "#,
        [user_id.into(), limit_value()],
    ))
    .all(connection)
    .await?;
    ensure_bounded(&automations)?;
    Ok(automations
        .into_iter()
        .map(ArchivedAutomation::from)
        .collect())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedAutomation {
    pub(crate) archive_id: String,
    pub(crate) kind: String,
    pub(crate) revision: u32,
    pub(crate) content: String,
    pub(crate) delivery_transport: String,
    pub(crate) timezone: String,
    pub(crate) recurrence_kind: String,
    pub(crate) local_time: String,
    pub(crate) weekdays_mask: u8,
    pub(crate) status: String,
    pub(crate) next_local_date: Option<String>,
    pub(crate) next_run_at_unix: Option<i64>,
    pub(crate) attention_local_date: Option<String>,
    pub(crate) attention_reason: Option<String>,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) paused_at_unix: Option<i64>,
    pub(crate) cancelled_at_unix: Option<i64>,
    pub(crate) agent_model_alias: Option<String>,
    pub(crate) agent_action_policy: Option<String>,
    pub(crate) agent_action_scope: Option<String>,
    pub(crate) agent_skill_name: Option<String>,
    pub(crate) agent_skill_revision: Option<u64>,
}

impl fmt::Debug for ArchivedAutomation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedAutomation")
            .field("archive_id", &self.archive_id)
            .field("revision", &self.revision)
            .field("content", &"[REDACTED]")
            .field("status", &self.status)
            .finish()
    }
}

impl ArchivedAutomation {
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
        if !matches!(self.kind.as_str(), "notification" | "routine" | "today")
            || (self.kind == "routine") != self.agent_model_alias.is_some()
            || (self.kind == "today" && self.agent_model_alias.is_some())
        {
            return Err(UserDataError::InvalidArchive("automation kind"));
        }
        if self
            .agent_model_alias
            .as_deref()
            .is_some_and(|alias| alias.trim().is_empty() || alias.len() > 128)
        {
            return Err(UserDataError::InvalidArchive("automation model alias"));
        }
        if self.agent_skill_name.is_some() != self.agent_skill_revision.is_some()
            || (self.agent_skill_name.is_some() && self.agent_model_alias.is_none())
            || self.agent_skill_revision == Some(0)
            || self
                .agent_skill_name
                .as_deref()
                .is_some_and(|name| crate::skill::validate_name(name).ok().as_deref() != Some(name))
        {
            return Err(UserDataError::InvalidArchive("routine skill pin"));
        }
        if self.agent_model_alias.is_some() != self.agent_action_policy.is_some()
            || self.agent_model_alias.is_some() != self.agent_action_scope.is_some()
            || self.agent_action_policy.as_deref().is_some_and(|policy| {
                !matches!(
                    policy,
                    "read_only" | "internal_write" | "external_write" | "destructive"
                )
            })
        {
            return Err(UserDataError::InvalidArchive("automation action policy"));
        }
        if self.agent_action_scope.as_deref().is_some_and(|scope| {
            !matches!(
                scope,
                "todos"
                    | "reminders"
                    | "todos,reminders"
                    | "automations"
                    | "todos,automations"
                    | "reminders,automations"
                    | "all"
            )
        }) {
            return Err(UserDataError::InvalidArchive("automation action scope"));
        }
        let state_matches = match self.status.as_str() {
            "active" => {
                self.next_local_date.is_some()
                    && self.next_run_at_unix.is_some()
                    && self.attention_local_date.is_none()
                    && self.attention_reason.is_none()
                    && self.paused_at_unix.is_none()
                    && self.cancelled_at_unix.is_none()
            }
            "needs_attention" => {
                self.next_local_date.is_none()
                    && self.next_run_at_unix.is_none()
                    && self.attention_local_date.is_some()
                    && matches!(
                        self.attention_reason.as_deref(),
                        Some("ambiguous" | "nonexistent")
                    )
                    && self.paused_at_unix.is_none()
                    && self.cancelled_at_unix.is_none()
            }
            "paused" => {
                self.next_local_date.is_none()
                    && self.next_run_at_unix.is_none()
                    && self.attention_local_date.is_none()
                    && self.attention_reason.is_none()
                    && self.paused_at_unix.is_some()
                    && self.cancelled_at_unix.is_none()
            }
            "cancelled" => {
                self.next_local_date.is_none()
                    && self.next_run_at_unix.is_none()
                    && self.attention_local_date.is_none()
                    && self.attention_reason.is_none()
                    && self.paused_at_unix.is_none()
                    && self.cancelled_at_unix.is_some()
            }
            _ => false,
        };
        if Uuid::parse_str(&self.archive_id).is_err()
            || self.revision == 0
            || !valid_text(&self.content, 1500)
            || !valid_transport(&self.delivery_transport)
            || self.timezone.parse::<Tz>().is_err()
            || !matches!(self.recurrence_kind.as_str(), "daily" | "weekly")
            || !valid_local_time(&self.local_time)
            || (self.recurrence_kind == "daily" && self.weekdays_mask != 127)
            || self
                .next_local_date
                .as_deref()
                .is_some_and(|value| !valid_local_date(value))
            || self
                .attention_local_date
                .as_deref()
                .is_some_and(|value| !valid_local_date(value))
            || self.weekdays_mask == 0
            || self.weekdays_mask > 127
            || !matches!(
                self.status.as_str(),
                "active" | "paused" | "needs_attention" | "cancelled"
            )
            || !state_matches
            || self.updated_at_unix < self.created_at_unix
        {
            Err(UserDataError::InvalidArchive("automation"))
        } else {
            Ok(())
        }
    }
}

#[derive(FromQueryResult)]
struct AutomationRow {
    archive_id: String,
    kind: String,
    revision: i64,
    content: String,
    delivery_transport: String,
    timezone: String,
    recurrence_kind: String,
    local_time: String,
    weekdays_mask: i64,
    status: String,
    next_local_date: Option<String>,
    next_run_at_unix: Option<i64>,
    attention_local_date: Option<String>,
    attention_reason: Option<String>,
    created_at_unix: i64,
    updated_at_unix: i64,
    paused_at_unix: Option<i64>,
    cancelled_at_unix: Option<i64>,
    agent_model_alias: Option<String>,
    agent_action_policy: Option<String>,
    agent_action_scope: Option<String>,
    agent_skill_name: Option<String>,
    agent_skill_revision: Option<i64>,
}

impl From<AutomationRow> for ArchivedAutomation {
    fn from(row: AutomationRow) -> Self {
        Self {
            archive_id: row.archive_id,
            kind: row.kind,
            revision: u32::try_from(row.revision).unwrap_or_default(),
            content: row.content,
            delivery_transport: row.delivery_transport,
            timezone: row.timezone,
            recurrence_kind: row.recurrence_kind,
            local_time: row.local_time,
            weekdays_mask: u8::try_from(row.weekdays_mask).unwrap_or_default(),
            status: row.status,
            next_local_date: row.next_local_date,
            next_run_at_unix: row.next_run_at_unix,
            attention_local_date: row.attention_local_date,
            attention_reason: row.attention_reason,
            created_at_unix: row.created_at_unix,
            updated_at_unix: row.updated_at_unix,
            paused_at_unix: row.paused_at_unix,
            cancelled_at_unix: row.cancelled_at_unix,
            agent_model_alias: row.agent_model_alias,
            agent_action_policy: row.agent_action_policy,
            agent_action_scope: row.agent_action_scope,
            agent_skill_name: row.agent_skill_name,
            agent_skill_revision: row
                .agent_skill_revision
                .and_then(|revision| u64::try_from(revision).ok()),
        }
    }
}

pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    automations: &[ArchivedAutomation],
    delivery_targets: &HashMap<String, String>,
) -> Result<HashMap<String, String>, UserDataError> {
    let mut automation_map = HashMap::new();
    for automation in automations {
        let address = delivery_targets.get(&automation.delivery_transport).ok_or(
            UserDataError::InvalidArchive("automation delivery transport"),
        )?;
        let automation_id = Uuid::new_v4().to_string();
        automation_map.insert(automation.archive_id.clone(), automation_id.clone());
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO automations (
                id, user_id, revision, content, delivery_transport, delivery_address,
                timezone, recurrence_kind, local_time, weekdays_mask, status,
                next_local_date, next_run_at_unix, attention_local_date, attention_reason,
                created_at_unix, updated_at_unix, paused_at_unix, cancelled_at_unix
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
                [
                    automation_id.clone().into(),
                    user_id.into(),
                    i64::from(automation.revision).into(),
                    automation.content.clone().into(),
                    automation.delivery_transport.clone().into(),
                    address.clone().into(),
                    automation.timezone.clone().into(),
                    automation.recurrence_kind.clone().into(),
                    automation.local_time.clone().into(),
                    i64::from(automation.weekdays_mask).into(),
                    automation.status.clone().into(),
                    automation.next_local_date.clone().into(),
                    automation.next_run_at_unix.into(),
                    automation.attention_local_date.clone().into(),
                    automation.attention_reason.clone().into(),
                    automation.created_at_unix.into(),
                    automation.updated_at_unix.into(),
                    automation.paused_at_unix.into(),
                    automation.cancelled_at_unix.into(),
                ],
            ))
            .await?;
        if let Some(model_alias) = automation.agent_model_alias.as_deref() {
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO agent_routines (automation_id, user_id, model_alias, action_policy, action_scope, created_at_unix, skill_name, skill_revision) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    [
                        automation_id.into(),
                        user_id.into(),
                        model_alias.into(),
                        automation
                            .agent_action_policy
                            .as_deref()
                            .expect("validated routine policy")
                            .into(),
                        automation
                            .agent_action_scope
                            .as_deref()
                            .expect("validated routine action scope")
                            .into(),
                        automation.created_at_unix.into(),
                        automation.agent_skill_name.clone().into(),
                        automation
                            .agent_skill_revision
                            .map(i64::try_from)
                            .transpose()
                            .map_err(|_| UserDataError::InvalidArchive("routine skill pin"))?
                            .into(),
                    ],
                ))
                .await?;
        } else if automation.kind == "today" {
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO today_deliveries (user_id, automation_id, created_at_unix) VALUES (?, ?, ?)",
                    [
                        user_id.into(),
                        automation_id.into(),
                        automation.created_at_unix.into(),
                    ],
                ))
                .await?;
        }
    }
    Ok(automation_map)
}

/// Routines and the Today delivery in the archive.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedAutomation;
    const NAME: &'static str = "automations";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedAutomation>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        automations: &[ArchivedAutomation],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut seen = std::collections::HashSet::new();
        for record in automations {
            record.validate()?;
            if !seen.insert(record.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate automation"));
            }
        }
        if automations
            .iter()
            .filter(|automation| automation.kind == "today")
            .count()
            > 1
        {
            return Err(UserDataError::InvalidArchive("today delivery count"));
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        automations: &'a [ArchivedAutomation],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move {
            let map = restore(transaction, user_id, automations, &ids.delivery_targets).await?;
            ids.record(Self::NAME, map);
            Ok(())
        })
    }
}
