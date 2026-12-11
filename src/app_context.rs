//! Every store and domain service, built once from the database connection. Features take what they
//! need from here (their tools, context sections, and workers) instead of each caller wiring
//! stores by hand.

use sea_orm::DatabaseConnection;

use crate::{
    api_token::ApiTokenStore,
    automation::{service::AutomationService, store::AutomationStore},
    behavior::BehaviorStore,
    calendar::CalendarService,
    companion::store::CompanionStore,
    conversation::store::ConversationStore,
    delivery::DeliveryOperationLocks,
    follow_up::store::FollowUpStore,
    identity::IdentityStore,
    memory::store::MemoryStore,
    model::catalog::ModelCatalogStore,
    moment::store::MomentStore,
    mood::store::MoodStore,
    observability::ObservabilityStore,
    proactive::store::ProactiveStore,
    project::store::ProjectStore,
    recall::{Recall, store::EmbeddingStore},
    reminder::store::ReminderStore,
    skill::store::SkillStore,
    terminal::TerminalInboxStore,
    today::TodayLoader,
    todo::{service::TodoService, store::TodoStore},
    user_data::UserDataStore,
    web::WebService,
};

#[derive(Clone)]
pub(crate) struct AppContext {
    /// Shared by everything that changes a deliverable item, so delivery and edits never race.
    pub(crate) delivery_locks: DeliveryOperationLocks,
    pub(crate) identities: IdentityStore,
    pub(crate) api_tokens: ApiTokenStore,
    pub(crate) observability: ObservabilityStore,
    pub(crate) user_data: UserDataStore,
    pub(crate) terminal_inbox: TerminalInboxStore,
    pub(crate) behaviors: BehaviorStore,
    pub(crate) model_catalog: ModelCatalogStore,
    pub(crate) conversations: ConversationStore,
    pub(crate) memories: MemoryStore,
    pub(crate) reminders: ReminderStore,
    pub(crate) todos: TodoService,
    pub(crate) automation_store: AutomationStore,
    pub(crate) automations: AutomationService,
    pub(crate) projects: ProjectStore,
    pub(crate) follow_ups: FollowUpStore,
    pub(crate) proactive: ProactiveStore,
    pub(crate) skills: SkillStore,
    pub(crate) companions: CompanionStore,
    pub(crate) moments: MomentStore,
    pub(crate) moods: MoodStore,
    pub(crate) calendars: CalendarService,
    /// The embedding model once it has loaded; search is keyword-only until then.
    pub(crate) recall: Recall,
    pub(crate) embeddings: EmbeddingStore,
    /// Present only when web search is configured.
    pub(crate) web: Option<WebService>,
}

impl AppContext {
    pub(crate) fn new(db: DatabaseConnection, web: Option<WebService>) -> Self {
        let delivery_locks = DeliveryOperationLocks::default();
        let automation_store = AutomationStore::from_connection(db.clone());
        let recall = Recall::default();
        Self {
            identities: IdentityStore::from_connection(db.clone()),
            api_tokens: ApiTokenStore::from_connection(db.clone()),
            observability: ObservabilityStore::from_connection(db.clone()),
            user_data: UserDataStore::from_connection(db.clone()),
            terminal_inbox: TerminalInboxStore::from_connection(db.clone()),
            behaviors: BehaviorStore::from_connection(db.clone()),
            model_catalog: ModelCatalogStore::from_connection(db.clone()),
            conversations: ConversationStore::from_connection(db.clone())
                .with_recall(recall.clone()),
            memories: MemoryStore::from_connection(db.clone()).with_recall(recall.clone()),
            reminders: ReminderStore::from_connection(db.clone()),
            todos: TodoService::with_operation_locks(
                TodoStore::from_connection(db.clone()),
                delivery_locks.clone(),
            ),
            automations: AutomationService::new(automation_store.clone(), delivery_locks.clone()),
            automation_store,
            projects: ProjectStore::from_connection(db.clone()),
            follow_ups: FollowUpStore::from_connection(db.clone()),
            proactive: ProactiveStore::from_connection(db.clone()).with_recall(recall.clone()),
            skills: SkillStore::from_connection(db.clone()),
            companions: CompanionStore::from_connection(db.clone()),
            moments: MomentStore::from_connection(db.clone()).with_recall(recall.clone()),
            moods: MoodStore::from_connection(db.clone()),
            calendars: CalendarService::from_connection(db.clone()),
            recall,
            embeddings: EmbeddingStore::from_connection(db.clone()),
            web,
            delivery_locks,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(pool: &sqlx::SqlitePool) -> Self {
        Self::new(
            sea_orm::SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
            None,
        )
    }

    /// What Today reads: the owner's todos, reminders, conversations, routines, projects, and
    /// calendars.
    pub(crate) fn today(&self) -> TodayLoader {
        TodayLoader {
            todos: self.todos.clone(),
            reminders: self.reminders.clone(),
            conversations: self.conversations.clone(),
            automations: self.automations.clone(),
            projects: self.projects.clone(),
            calendars: self.calendars.clone(),
        }
    }
}
