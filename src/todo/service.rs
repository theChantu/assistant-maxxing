use chrono::{DateTime, Utc};

use crate::{delivery::DeliveryOperationLocks, identity::UserId};

use super::{
    CompletedTodo, CreateTodoRequest, Todo, TodoDetails, TodoError, TodoId, TodoListFilter,
    TodoMutationOutcome, TodoPatch, store::TodoStore,
};

#[derive(Clone, Debug)]
pub(crate) struct TodoService {
    store: TodoStore,
    operation_locks: DeliveryOperationLocks,
}

impl TodoService {
    #[cfg(test)]
    pub(crate) fn new(store: TodoStore) -> Self {
        Self {
            store,
            operation_locks: DeliveryOperationLocks::default(),
        }
    }

    pub(crate) fn with_operation_locks(
        store: TodoStore,
        operation_locks: DeliveryOperationLocks,
    ) -> Self {
        Self {
            store,
            operation_locks,
        }
    }

    pub(crate) async fn create(
        &self,
        user_id: UserId,
        request: &CreateTodoRequest,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store
            .create(user_id, request, idempotency_key, now)
            .await
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: TodoListFilter,
        limit: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<Todo>, TodoError> {
        self.store.list(user_id, filter, limit, now).await
    }

    pub(crate) async fn show(&self, user_id: UserId, id: TodoId) -> Result<TodoDetails, TodoError> {
        self.store.show(user_id, id).await
    }

    pub(crate) async fn recent_completed(
        &self,
        user_id: UserId,
        limit: u32,
    ) -> Result<Vec<CompletedTodo>, TodoError> {
        self.store.recent_completed(user_id, limit).await
    }

    pub(crate) async fn update(
        &self,
        user_id: UserId,
        id: TodoId,
        patch: &TodoPatch,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store
            .update(user_id, id, patch, idempotency_key, now)
            .await
    }

    pub(crate) async fn update_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        patch: &TodoPatch,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store
            .update_if_revision(user_id, id, expected_revision, patch, idempotency_key, now)
            .await
    }

    pub(crate) async fn complete(
        &self,
        user_id: UserId,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store.complete(user_id, id, idempotency_key, now).await
    }

    pub(crate) async fn complete_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store
            .complete_if_revision(user_id, id, expected_revision, idempotency_key, now)
            .await
    }

    pub(crate) async fn reopen(
        &self,
        user_id: UserId,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store.reopen(user_id, id, idempotency_key, now).await
    }

    pub(crate) async fn reopen_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store
            .reopen_if_revision(user_id, id, expected_revision, idempotency_key, now)
            .await
    }

    pub(crate) async fn cancel(
        &self,
        user_id: UserId,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store.cancel(user_id, id, idempotency_key, now).await
    }

    pub(crate) async fn cancel_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        let _guard = self.operation_locks.guard(user_id).await;
        self.store
            .cancel_if_revision(user_id, id, expected_revision, idempotency_key, now)
            .await
    }
}
