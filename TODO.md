# TODO

The full product and technical plan is in [ROADMAP.md](ROADMAP.md).

- [x] Add invite-only multi-user identity and strict data isolation
- [x] Build the OpenRouter and local multi-provider model gateway
- [x] Add per-user model selection from administrator-approved aliases
- [x] Persist multi-turn conversations with bounded context
- [x] Add native tool calling with approval-gated writes
- [x] Expose reminder scheduling, listing, and cancellation as tools
- [x] Refactor Telegram-specific orchestration into a transport-agnostic assistant core, with Telegram, HTTP API, and CLI adapters sharing the same application services
- [x] Add hybrid long-term memory with review and deletion controls
- [x] Add owner-isolated todos with lifecycle history, filtering, approvals, and optional due notifications
- [x] Add safe Tavily-backed web search and focused fetch with citations and per-user daily limits
- [x] Route reminder notifications through a durable owner-scoped delivery outbox with bounded retries
- [x] Add deterministic daily and selected-weekday notification automations on the durable delivery outbox
- [x] Add opt-in bounded proactive todo check-ins with quiet hours, local-day limits, snooze, strict model leases, and durable delivery
- [x] Add a default Ratatui workspace, terminal-only owner bootstrap, durable terminal inbox, headless mode, and authenticated local reattachment
- [x] Make SeaORM the single application-facing persistence API, with isolated SQLite-specific SQL executed through SeaORM
  - [x] Add the shared SQLx-pool bridge and migrate terminal inbox, API token, and web usage stores
  - [x] Migrate identity and model catalog stores (keep account-disable queue reconciliation as isolated SQL through SeaORM)
  - [x] Migrate reminder and todo stores together on SeaORM transactions, including linked due notifications
  - [x] Migrate automation schedules, receipts, and occurrence/outbox writes on SeaORM transactions
  - [x] Migrate delivery enqueue, claims, recovery, and completion through SeaORM transactions
  - [x] Migrate proactive settings, event ordering, and disable cleanup through SeaORM transactions
  - [x] Migrate proactive run claims, generation, and retry scheduling through SeaORM transactions
  - [x] Add typed conversation, message, invocation, and tool-call entities; migrate context and history reads
  - [x] Migrate conversation round and invocation failure transitions to SeaORM
  - [x] Migrate conversation invocation and round creation through immediate SeaORM transactions
  - [x] Add typed memory and source entities; migrate owner-scoped memory list and lookup reads
  - [x] Run memory FTS5 context search through bound SeaORM SQL and migrate inference-setting reads
  - [x] Migrate memory deletion and inference toggle/job cancellation through SeaORM transactions
  - [x] Migrate extraction enqueue, atomic claim, retry, cancellation, and stale-claim recovery through SeaORM
  - [x] Migrate bounded memory exports and atomic invocation memory pins through SeaORM
  - [x] Migrate memory creation, editing, extraction completion, and source-aware deduplication
  - [x] Finish migrating conversation approvals, completion, recovery, and lifecycle operations
    - [x] Migrate inbound idempotency and conversation create, activate, and delete transitions
    - [x] Migrate approval listing, claiming, completion, resume, expiration, and restart recovery
    - [x] Migrate round/tool completion, extraction enqueue, and bounded conversation exports
  - [x] Replace the temporary SQLx pool bridge and direct SQLx store calls with one SeaORM connection shared by all stores and workers
  - [x] Move database initialization and migrations behind SeaORM; remove direct SQLx from application code

## Optional features
- [x] Add rolling conversation summaries and explicit per-user state
- [x] Add memory provenance, confidence, explicit contradiction handling, and expiration
- [x] Add bounded daily and weekly autonomous routines with durable claims, advisory model runs, lifecycle controls, and outbox delivery
- [x] Add resumable tool approvals, idempotency, and execution audit logs
- [x] Add configurable companion behavior profiles and low-energy reply flows
- [x] Add content-free owner usage and administrator reliability observability with bounded windows
- [x] Add schema-versioned portable user export, atomic idempotent restore, confirmed account deletion, and tested SQLite backup/restore
- [x] Add an evaluation harness for memory, tool use, proactivity, and tone
