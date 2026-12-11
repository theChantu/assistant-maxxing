use chrono::{DateTime, TimeDelta, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, DatabaseConnection, DbBackend, EntityTrait, FromQueryResult,
    QueryFilter, Statement,
};
#[cfg(test)]
use sqlx::SqlitePool;
use thiserror::Error;

use crate::{
    entity::{game_advice_invocation, user},
    identity::UserId,
};

pub(crate) struct GameAdviceTelemetry<'a> {
    pub(crate) user_id: UserId,
    pub(crate) status: &'a str,
    pub(crate) selected_model_alias: Option<&'a str>,
    pub(crate) actual_provider_model_id: Option<&'a str>,
    pub(crate) failure_kind: Option<&'a str>,
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) total_tokens: Option<u64>,
    pub(crate) provider_cost: Option<f64>,
    pub(crate) latency_ms: u64,
    pub(crate) started_at: DateTime<Utc>,
    pub(crate) completed_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageWindow {
    Hours24,
    Days7,
    Days30,
}

impl UsageWindow {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
        }
    }

    fn start(self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            Self::Hours24 => now - TimeDelta::hours(24),
            Self::Days7 => now - TimeDelta::days(7),
            Self::Days30 => now - TimeDelta::days(30),
        }
    }
}

impl TryFrom<&str> for UsageWindow {
    type Error = ObservabilityError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "24h" => Ok(Self::Hours24),
            "7d" => Ok(Self::Days7),
            "30d" => Ok(Self::Days30),
            _ => Err(ObservabilityError::InvalidWindow),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsageReport {
    pub(crate) window: UsageWindow,
    pub(crate) all_users: bool,
    pub(crate) invocations: u64,
    pub(crate) succeeded_invocations: u64,
    pub(crate) failed_invocations: u64,
    pub(crate) active_invocations: u64,
    pub(crate) retry_attempts: u64,
    pub(crate) users: u64,
    pub(crate) rounds: u64,
    pub(crate) failed_rounds: u64,
    pub(crate) tool_calls: u64,
    pub(crate) prompt_tokens: u64,
    /// The part of `prompt_tokens` the provider served from its prompt cache.
    pub(crate) cached_prompt_tokens: u64,
    pub(crate) completion_tokens: u64,
    pub(crate) total_tokens: u64,
    pub(crate) usage_reported_rounds: u64,
    pub(crate) reported_cost_usd: Option<f64>,
    pub(crate) costed_rounds: u64,
    pub(crate) average_round_latency_ms: Option<f64>,
    pub(crate) maximum_round_latency_ms: Option<u64>,
    pub(crate) models: Vec<UsageGroup>,
    pub(crate) failures: Vec<UsageGroup>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageGroup {
    pub(crate) label: String,
    pub(crate) count: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct ObservabilityStore {
    db: DatabaseConnection,
}

impl ObservabilityStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    pub(crate) async fn record_game_advice(
        &self,
        telemetry: GameAdviceTelemetry<'_>,
    ) -> Result<(), ObservabilityError> {
        game_advice_invocation::Entity::insert(game_advice_invocation::ActiveModel {
            id: Set(uuid::Uuid::new_v4().to_string()),
            user_id: Set(telemetry.user_id.as_i64()),
            status: Set(telemetry.status.to_owned()),
            selected_model_alias: Set(telemetry.selected_model_alias.map(str::to_owned)),
            actual_provider_model_id: Set(telemetry.actual_provider_model_id.map(str::to_owned)),
            failure_kind: Set(telemetry.failure_kind.map(str::to_owned)),
            prompt_tokens: Set(optional_i64(telemetry.prompt_tokens)?),
            completion_tokens: Set(optional_i64(telemetry.completion_tokens)?),
            total_tokens: Set(optional_i64(telemetry.total_tokens)?),
            provider_cost: Set(telemetry.provider_cost),
            latency_ms: Set(i64::try_from(telemetry.latency_ms)
                .map_err(|_| ObservabilityError::InvalidStoredValue)?),
            started_at_unix: Set(telemetry.started_at.timestamp()),
            completed_at_unix: Set(telemetry.completed_at.timestamp()),
        })
        .exec_without_returning(&self.db)
        .await?;
        Ok(())
    }

    pub(crate) async fn report(
        &self,
        requester_id: UserId,
        all_users: bool,
        window: UsageWindow,
        now: DateTime<Utc>,
    ) -> Result<UsageReport, ObservabilityError> {
        let requester = user::Entity::find_by_id(requester_id.as_i64())
            .filter(user::Column::Status.eq("active"))
            .one(&self.db)
            .await?
            .ok_or(ObservabilityError::Forbidden)?;
        if all_users && requester.role != "admin" {
            return Err(ObservabilityError::Forbidden);
        }
        let user_id = (!all_users).then_some(requester_id);
        let user_value = user_id.map(UserId::as_i64);
        let start = window.start(now).timestamp();
        let end = now.timestamp();
        let values = || {
            [
                user_value.into(),
                user_value.into(),
                start.into(),
                end.into(),
            ]
        };
        let summary = SummaryRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            WITH scoped AS (
                SELECT id, user_id, attempt_number, status, total_rounds, total_tool_calls
                FROM model_invocations
                WHERE (? IS NULL OR user_id = ?)
                    AND started_at_unix BETWEEN ? AND ?
                    AND origin_transport != 'restore'
            ), scoped_rounds AS (
                SELECT rounds.status, rounds.prompt_tokens, rounds.cached_prompt_tokens,
                    rounds.completion_tokens,
                    rounds.total_tokens, rounds.provider_cost,
                    rounds.started_at_unix_ms, rounds.completed_at_unix_ms
                FROM model_invocation_rounds AS rounds
                JOIN scoped ON scoped.id = rounds.model_invocation_id
            )
            SELECT
                (SELECT COUNT(*) FROM scoped) AS invocations,
                (SELECT COUNT(*) FROM scoped WHERE status = 'succeeded') AS succeeded_invocations,
                (SELECT COUNT(*) FROM scoped WHERE status = 'failed') AS failed_invocations,
                (SELECT COUNT(*) FROM scoped
                    WHERE status IN ('running', 'awaiting_approval')) AS active_invocations,
                (SELECT COUNT(*) FROM scoped WHERE attempt_number > 1) AS retry_attempts,
                (SELECT COUNT(DISTINCT user_id) FROM scoped) AS users,
                (SELECT COUNT(*) FROM scoped_rounds) AS rounds,
                (SELECT COUNT(*) FROM scoped_rounds WHERE status = 'failed') AS failed_rounds,
                (SELECT COALESCE(SUM(total_tool_calls), 0) FROM scoped) AS tool_calls,
                (SELECT COALESCE(SUM(prompt_tokens), 0) FROM scoped_rounds) AS prompt_tokens,
                (SELECT COALESCE(SUM(cached_prompt_tokens), 0) FROM scoped_rounds)
                    AS cached_prompt_tokens,
                (SELECT COALESCE(SUM(completion_tokens), 0) FROM scoped_rounds)
                    AS completion_tokens,
                (SELECT COALESCE(SUM(total_tokens), 0) FROM scoped_rounds) AS total_tokens,
                (SELECT COUNT(*) FROM scoped_rounds WHERE total_tokens IS NOT NULL)
                    AS usage_reported_rounds,
                (SELECT SUM(provider_cost) FROM scoped_rounds) AS reported_cost_usd,
                (SELECT COUNT(*) FROM scoped_rounds WHERE provider_cost IS NOT NULL)
                    AS costed_rounds,
                (SELECT AVG(completed_at_unix_ms - started_at_unix_ms)
                    FROM scoped_rounds WHERE completed_at_unix_ms IS NOT NULL)
                    AS average_round_latency_ms,
                (SELECT MAX(completed_at_unix_ms - started_at_unix_ms)
                    FROM scoped_rounds WHERE completed_at_unix_ms IS NOT NULL)
                    AS maximum_round_latency_ms
            "#,
            values(),
        ))
        .one(&self.db)
        .await?
        .ok_or(ObservabilityError::InvalidStoredValue)?;
        let models = grouped_rows(
            &self.db,
            r#"
            SELECT selected_model_alias AS label, COUNT(*) AS count
            FROM model_invocations
            WHERE (? IS NULL OR user_id = ?)
                AND started_at_unix BETWEEN ? AND ?
                AND origin_transport != 'restore'
            GROUP BY selected_model_alias
            ORDER BY count DESC, label
            LIMIT 5
            "#,
            values(),
        )
        .await?;
        let failures = grouped_rows(
            &self.db,
            r#"
            SELECT failure_kind AS label, COUNT(*) AS count
            FROM model_invocations
            WHERE (? IS NULL OR user_id = ?)
                AND started_at_unix BETWEEN ? AND ?
                AND origin_transport != 'restore'
                AND status = 'failed' AND failure_kind IS NOT NULL
            GROUP BY failure_kind
            ORDER BY count DESC, label
            LIMIT 5
            "#,
            values(),
        )
        .await?;
        summary.into_report(window, all_users, models, failures)
    }
}

async fn grouped_rows(
    db: &DatabaseConnection,
    sql: &str,
    values: impl IntoIterator<Item = sea_orm::Value>,
) -> Result<Vec<UsageGroup>, ObservabilityError> {
    GroupRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        values,
    ))
    .all(db)
    .await?
    .into_iter()
    .map(|row| {
        if row.label.trim().is_empty() {
            return Err(ObservabilityError::InvalidStoredValue);
        }
        Ok(UsageGroup {
            label: row.label,
            count: nonnegative_u64(row.count)?,
        })
    })
    .collect()
}

#[derive(FromQueryResult)]
struct SummaryRow {
    invocations: i64,
    succeeded_invocations: i64,
    failed_invocations: i64,
    active_invocations: i64,
    retry_attempts: i64,
    users: i64,
    rounds: i64,
    failed_rounds: i64,
    tool_calls: i64,
    prompt_tokens: i64,
    cached_prompt_tokens: i64,
    completion_tokens: i64,
    total_tokens: i64,
    usage_reported_rounds: i64,
    reported_cost_usd: Option<f64>,
    costed_rounds: i64,
    average_round_latency_ms: Option<f64>,
    maximum_round_latency_ms: Option<i64>,
}

impl SummaryRow {
    fn into_report(
        self,
        window: UsageWindow,
        all_users: bool,
        models: Vec<UsageGroup>,
        failures: Vec<UsageGroup>,
    ) -> Result<UsageReport, ObservabilityError> {
        if self
            .reported_cost_usd
            .is_some_and(|cost| !cost.is_finite() || cost < 0.0)
            || self
                .average_round_latency_ms
                .is_some_and(|latency| !latency.is_finite() || latency < 0.0)
        {
            return Err(ObservabilityError::InvalidStoredValue);
        }
        Ok(UsageReport {
            window,
            all_users,
            invocations: nonnegative_u64(self.invocations)?,
            succeeded_invocations: nonnegative_u64(self.succeeded_invocations)?,
            failed_invocations: nonnegative_u64(self.failed_invocations)?,
            active_invocations: nonnegative_u64(self.active_invocations)?,
            retry_attempts: nonnegative_u64(self.retry_attempts)?,
            users: nonnegative_u64(self.users)?,
            rounds: nonnegative_u64(self.rounds)?,
            failed_rounds: nonnegative_u64(self.failed_rounds)?,
            tool_calls: nonnegative_u64(self.tool_calls)?,
            prompt_tokens: nonnegative_u64(self.prompt_tokens)?,
            cached_prompt_tokens: nonnegative_u64(self.cached_prompt_tokens)?,
            completion_tokens: nonnegative_u64(self.completion_tokens)?,
            total_tokens: nonnegative_u64(self.total_tokens)?,
            usage_reported_rounds: nonnegative_u64(self.usage_reported_rounds)?,
            reported_cost_usd: self.reported_cost_usd,
            costed_rounds: nonnegative_u64(self.costed_rounds)?,
            average_round_latency_ms: self.average_round_latency_ms,
            maximum_round_latency_ms: self
                .maximum_round_latency_ms
                .map(nonnegative_u64)
                .transpose()?,
            models,
            failures,
        })
    }
}

#[derive(FromQueryResult)]
struct GroupRow {
    label: String,
    count: i64,
}

fn nonnegative_u64(value: i64) -> Result<u64, ObservabilityError> {
    value
        .try_into()
        .map_err(|_| ObservabilityError::InvalidStoredValue)
}

fn optional_i64(value: Option<u64>) -> Result<Option<i64>, ObservabilityError> {
    value
        .map(|value| i64::try_from(value).map_err(|_| ObservabilityError::InvalidStoredValue))
        .transpose()
}

#[derive(Debug, Error)]
pub(crate) enum ObservabilityError {
    #[error("observability database operation failed")]
    Orm(#[from] sea_orm::DbErr),
    #[error("usage window is invalid")]
    InvalidWindow,
    #[error("stored observability value is invalid")]
    InvalidStoredValue,
    #[error("usage report is unavailable")]
    Forbidden,
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone};
    use sqlx::sqlite::SqliteConnectOptions;

    use super::{ObservabilityError, ObservabilityStore, UsageGroup, UsageWindow};
    use crate::{
        conversation::{InvocationOrigin, InvocationPlan, RoundSuccess, store::ConversationStore},
        identity::IdentityStore,
        storage::connect_with_options,
        transport::{
            ExternalId, OperationId, SourceEvent, Transport, test_delivery_target, test_principal,
        },
    };

    #[tokio::test]
    async fn reports_bounded_owner_scoped_usage_and_cross_user_reliability() {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let now = timestamp();
        let admin = identities
            .bootstrap_admin(&test_principal("admin"), chrono_tz::UTC, now)
            .await
            .unwrap();
        let invite = identities.create_invite(admin.id, now).await.unwrap();
        let member = identities
            .redeem_invite(
                &test_principal("member"),
                &invite.token,
                chrono_tz::UTC,
                now,
            )
            .await
            .unwrap();
        let conversations = ConversationStore::new(pool.clone());

        let failed_start = now - TimeDelta::hours(1);
        let failed_invocation =
            begin_invocation(&conversations, admin.id, "admin-failure", failed_start).await;
        let (failed_round, _) = conversations
            .begin_round(
                admin.id,
                &failed_invocation,
                failed_start + TimeDelta::milliseconds(100),
            )
            .await
            .unwrap();
        conversations
            .fail_round(
                admin.id,
                &failed_round,
                "timeout",
                None,
                failed_start + TimeDelta::milliseconds(350),
            )
            .await
            .unwrap();
        conversations
            .fail_invocation(
                admin.id,
                &failed_invocation,
                "timeout",
                None,
                failed_start + TimeDelta::milliseconds(350),
            )
            .await
            .unwrap();
        sqlx::query("UPDATE model_invocations SET attempt_number = 2 WHERE id = ?")
            .bind(&failed_invocation)
            .execute(&pool)
            .await
            .unwrap();

        let success_start = now - TimeDelta::hours(2);
        let success_invocation =
            begin_invocation(&conversations, member.id, "member-success", success_start).await;
        let (success_round, _) = conversations
            .begin_round(
                member.id,
                &success_invocation,
                success_start + TimeDelta::milliseconds(100),
            )
            .await
            .unwrap();
        let round = conversations
            .complete_round(
                member.id,
                &success_invocation,
                &success_round,
                &RoundSuccess {
                    text: Some("response content is not read by observability"),
                    tool_calls: &[],
                    actual_provider_model_id: Some("provider-model"),
                    provider_request_id: Some("request-id"),
                    finish_reason: "stop",
                    prompt_tokens: Some(10),
                    completion_tokens: Some(2),
                    total_tokens: Some(12),
                    provider_cost: Some(0.01),
                    cached_prompt_tokens: Some(4),
                },
                success_start + TimeDelta::milliseconds(600),
            )
            .await
            .unwrap();
        conversations
            .complete_invocation(
                member.id,
                &success_invocation,
                &round.assistant_message_id,
                None,
                false,
                success_start + TimeDelta::milliseconds(600),
            )
            .await
            .unwrap();

        begin_invocation(
            &conversations,
            admin.id,
            "outside-window",
            now - TimeDelta::days(31),
        )
        .await;

        let observability = ObservabilityStore::new(pool);
        let owner = observability
            .report(admin.id, false, UsageWindow::Days30, now)
            .await
            .unwrap();
        assert_eq!(owner.invocations, 1);
        assert_eq!(owner.failed_invocations, 1);
        assert_eq!(owner.succeeded_invocations, 0);
        assert_eq!(owner.retry_attempts, 1);
        assert_eq!(owner.users, 1);
        assert_eq!(owner.average_round_latency_ms, Some(250.0));
        assert_eq!(owner.maximum_round_latency_ms, Some(250));
        assert_eq!(
            owner.failures,
            vec![UsageGroup {
                label: "timeout".to_owned(),
                count: 1
            }]
        );

        let system = observability
            .report(admin.id, true, UsageWindow::Days30, now)
            .await
            .unwrap();
        assert!(system.all_users);
        assert_eq!(system.invocations, 2);
        assert_eq!(system.succeeded_invocations, 1);
        assert_eq!(system.failed_invocations, 1);
        assert_eq!(system.users, 2);
        assert_eq!(system.rounds, 2);
        assert_eq!(system.failed_rounds, 1);
        assert_eq!(system.prompt_tokens, 10);
        assert_eq!(system.cached_prompt_tokens, 4);
        assert_eq!(system.completion_tokens, 2);
        assert_eq!(system.total_tokens, 12);
        assert_eq!(system.usage_reported_rounds, 1);
        assert_eq!(system.reported_cost_usd, Some(0.01));
        assert_eq!(system.costed_rounds, 1);
        assert_eq!(system.average_round_latency_ms, Some(375.0));
        assert_eq!(system.maximum_round_latency_ms, Some(500));
        assert_eq!(
            system.models,
            vec![UsageGroup {
                label: "default".to_owned(),
                count: 2
            }]
        );
    }

    #[tokio::test]
    async fn rejects_unknown_requesters_and_non_admin_system_scope() {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let admin = identities
            .bootstrap_admin(&test_principal("admin"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let invite = identities
            .create_invite(admin.id, timestamp())
            .await
            .unwrap();
        let member = identities
            .redeem_invite(
                &test_principal("member"),
                &invite.token,
                chrono_tz::UTC,
                timestamp(),
            )
            .await
            .unwrap();
        let observability = ObservabilityStore::new(pool);

        assert!(matches!(
            observability
                .report(
                    crate::identity::UserId::from_i64(999),
                    false,
                    UsageWindow::Days7,
                    timestamp()
                )
                .await,
            Err(ObservabilityError::Forbidden)
        ));
        assert!(matches!(
            observability
                .report(member.id, true, UsageWindow::Days7, timestamp())
                .await,
            Err(ObservabilityError::Forbidden)
        ));
    }

    async fn begin_invocation(
        store: &ConversationStore,
        user_id: crate::identity::UserId,
        operation: &str,
        at: chrono::DateTime<chrono::Utc>,
    ) -> String {
        let source = source(operation);
        let inbound = store
            .append_inbound(user_id, &source, operation, at)
            .await
            .unwrap();
        store
            .begin_invocation(
                user_id,
                &inbound.conversation_id,
                &inbound.message_id,
                &InvocationPlan {
                    selected_model_alias: "default",
                    requested_model_id: "model",
                    context_window_tokens: 8_192,
                    estimated_input_tokens: 100,
                    requested_output_tokens: 2_048,
                    included_message_count: 2,
                    summary: None,
                },
                &InvocationOrigin {
                    source,
                    delivery_target: test_delivery_target(operation),
                    timezone: chrono_tz::UTC,
                },
                at,
            )
            .await
            .unwrap()
    }

    fn source(operation: &str) -> SourceEvent {
        SourceEvent::new(
            Transport::new("test").unwrap(),
            ExternalId::new(operation).unwrap(),
            OperationId::new(operation).unwrap(),
            operation.as_bytes(),
        )
    }

    fn timestamp() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc
            .with_ymd_and_hms(2026, 9, 20, 12, 0, 0)
            .single()
            .unwrap()
    }
}
