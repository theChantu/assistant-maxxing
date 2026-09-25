# Roadmap

## Product Direction

Build an invitation-only, multi-user companion with an integrated terminal workspace plus Telegram,
HTTP, and standalone CLI access, along with:

- Strict isolation between users
- Administrator-approved OpenRouter and local model choices
- Persistent conversations and hybrid long-term memory
- User-facing to-dos and reminders
- Bounded proactive check-ins and recurring automations
- Automatic read-only tools
- Approval-gated write and destructive tools
- Web search, local Markdown vaults, and Google Calendar

The application should remain one Rust service backed by SQLite until usage requires multiple
instances or demonstrates sustained database contention.

## Product Terms

These concepts remain distinct even when they share execution infrastructure:

| Term | Meaning |
| --- | --- |
| Todo | A user-managed actionable item |
| Reminder | A one-time notification |
| Automation | A recurring user-defined behavior |
| Job | An internal durable execution attempt |
| Tool call | An action requested by the model |
| Approval | User authorization for a side effect |

Todos, reminders, and automations should not become one polymorphic domain table. Schedules,
jobs, retries, and delivery can be shared after a second scheduled domain proves the common
abstraction.

## Architecture

```text
Terminal TUI / Telegram / HTTP / CLI Adapters
      |
Identity and Authorization
      |
Conversation Service
      |
Assistant Engine
  |        |         |
Context   Memory   Tool Registry
                     |
              Policy / Approvals
                     |
          Domain and Integration Tools
                     |
         Jobs / Scheduler / Outbox
```

Recommended module boundaries:

| Module | Responsibility |
| --- | --- |
| `identity` | Users, external transport identities, invitations, roles, and account status |
| `application` | Authorized transport-neutral operations over domain services |
| `command` | Shared command catalog, parsing, execution outcomes, and presentation data |
| `conversation` | Threads, messages, summaries, and context selection |
| `assistant` | Bounded model and tool orchestration |
| `behavior` | Explicit companion profiles and temporary interaction modes |
| `observability` | Content-free owner usage and administrator reliability aggregation |
| `model` | Provider-neutral gateway, model catalog, capabilities, and adapters |
| `memory` | Explicit and conservatively inferred durable memories |
| `tools` | Registry, schemas, validation, policy, and execution |
| `approval` | Immutable pending actions and confirmation lifecycle |
| `todo` | User-facing tasks and state transitions |
| `reminder` | One-time scheduled notifications |
| `automation` | Deterministic recurring schedules and occurrences |
| `proactive` | Opt-in bounded check-in policy, generation runs, and model worker |
| `jobs` | Durable execution queue, claims, retries, and run history |
| `delivery` | Transport-neutral outbox and retryable outbound messages |
| `integrations` | Web, Markdown vault, and calendar adapters |
| `telegram` | Transport-specific updates and callbacks |
| `http` | Versioned bearer-authenticated JSON API and health endpoints |
| `terminal` | Full-screen workspace, authenticated local attachment, and durable notification inbox |
| `cli` | Standalone HTTP client, terminal presentation, and local artifact writes |
| `storage` | SQLite setup, migrations, and the SeaORM persistence boundary |
| `app` | Worker supervision and coordinated shutdown |

Do not introduce microservices, dynamic plugins, a workflow language, or a vector database
without a demonstrated need.

## Model Providers

The assistant must not depend directly on one provider's request schema. `Assistant` talks to a
provider-neutral `ModelGateway`, which resolves a stable model alias through an administrator
controlled catalog and invokes exactly one provider adapter.

```text
Assistant
   |
ModelGateway
   |
ModelCatalog
   |
   +-- OpenRouterProvider
   +-- OpenAiCompatibleProvider
```

Initial provider support:

- OpenRouter through its OpenAI-compatible chat completions API
- Administrator-configured local OpenAI-compatible endpoints such as Ollama and LM Studio

Deployment configuration owns provider URLs and credentials. Users choose only from stable model
aliases approved by the administrator. User-supplied endpoint URLs and credentials are deferred.

### Model Contract

Provider-neutral requests support:

- System, user, assistant, and tool messages
- Text and image content parts
- JSON Schema tool definitions and tool results
- Output token limits and optional sampling settings
- Optional structured output

Provider-neutral responses include:

- Text content and normalized tool calls
- A normalized finish reason
- Token usage and optional provider-reported cost
- Provider request ID and actual model identifier

Provider failures normalize to safe categories: authentication, rate limited, timeout,
unavailable, invalid request, unsupported capability, invalid response, content rejected, and
configuration. Provider response bodies must not appear in errors, logs, Telegram messages, or
persisted failure details.

### Usage And Reliability Observability

Observability derives bounded 24-hour, 7-day, or 30-day reports from model invocation and round
metadata rather than copying content into a separate event stream. Owner reports expose invocation,
round, tool-call, token, provider-reported cost, retry, and model-alias totals. Administrator status
reports add cross-user success rate, active and failed work, millisecond round latency, and normalized
failure categories. Prompts, responses, memory content, tool arguments, and tool results are never
observability dimensions. Token and cost coverage must be explicit because compatible providers may
omit either. Deleting conversation history removes the associated invocation metadata.

### Model Catalog

Each model alias declares capabilities rather than inheriting assumptions from an API shape:

- Text
- Tools
- Vision
- Structured output
- Streaming
- Parallel tools
- Tool choice
- Context window
- Maximum output tokens

The gateway rejects unsupported requests before contacting a provider. Provider model APIs may
validate configured metadata, but must not automatically expose newly discovered models.

Non-secret providers and aliases belong in an administrator-managed configuration file. API keys
remain in environment variables referenced by that file. Startup rejects duplicate aliases,
unknown providers, invalid URLs, and impossible capability combinations.

Each user setting may store an explicit model selection; without one, the user follows the
administrator default. Conversations and model invocation records retain both the selected alias
and the actual provider model identifier. Background purposes such as summarization, memory
extraction, and proactive generation use explicit deployment-configured aliases rather than an
automatic router.

### Routing Policy

The application does not automatically switch models, providers, or endpoints after a failure.
A complete tool-calling turn remains on the same model alias so tool-call identifiers and provider
semantics stay consistent.

OpenRouter requests:

- Send one `model` and never use multi-model fallback fields.
- Allow OpenRouter to route that same model across upstream hosts.
- Set `provider.data_collection` to `deny`.
- Require parameter support when tools or structured output are requested.
- Send an opaque internal user identifier instead of Telegram identity data.

Local endpoint URLs are static administrator configuration. Their capabilities are declared per
model because OpenAI compatibility is partial. For example, a local endpoint may support tools
and base64 vision while omitting `tool_choice` or remote image URLs.

### Images

Images are represented internally as validated attachments rather than provider URLs. Telegram
downloads enforce MIME type, byte-size, and dimension limits. Provider adapters encode the same
attachment as a data URL or base64 payload according to model capabilities. Image bytes and
encoded payloads must never be logged.

### Provider Testing

A shared conformance suite covers text, tool calls, tool results, images, usage, empty responses,
invalid JSON, rate limits, timeouts, capability rejection, and error redaction. Adapter-specific
tests verify OpenRouter privacy fields, the absence of application-level fallback, local optional
authentication, and omission of unsupported parameters.

## Data Ownership

Every tenant-owned record must include `user_id`. Repository operations must require a user ID,
and tests must verify that one user cannot read or mutate another user's records.

Identity tables:

- `users`
- `user_identities`
- `user_settings`
- `invite_codes`

Conversation and memory tables:

- `conversations`
- `messages`
- `conversation_summaries`
- `memories`

Productivity tables:

- `todos`
- `reminders`, extended with `user_id`
- `automations`
- `automation_occurrences`

Execution and safety tables:

- `jobs`
- `job_attempts`
- `approvals`
- `tool_runs`
- `model_invocations`
- `delivery_outbox`
- `delivery_attempts`

Integration tables:

- `integration_accounts`
- `vaults`
- `documents`

The local terminal identity becomes the initial administrator. If configured, `TELEGRAM_OWNER_ID`
is linked to that same account. The administrator creates hashed, expiring, one-time invitation
codes for additional users. Private Telegram chats provide remote onboarding; linked users may use
personal expiring HTTP bearer tokens.

## Assistant Turn

Each inbound assistant turn follows this flow:

1. Authenticate the transport identity and resolve it to an active user.
2. Reject unknown, disabled, group, or mismatched users.
3. Persist the inbound message before invoking the model.
4. Load recent messages, a conversation summary, relevant memories, and available tool schemas.
5. Ask the model for text or native tool calls.
6. Validate tool names and arguments against server-owned schemas.
7. Execute read-only tools automatically.
8. Persist write actions as approvals and ask the user to approve or reject them.
9. Feed successful tool results back to the model.
10. Stop after a bounded number of tool rounds.
11. Persist the final assistant response.
12. Deliver through a durable outbox.

Use tool calls normalized by the selected provider adapter. If a configured model does not
support tools, normal chat remains available while tools are explicitly disabled. Do not treat
JSON embedded in model text as a trusted tool call.

## Tool Safety

| Risk | Initial policy |
| --- | --- |
| Read-only | Execute automatically |
| Internal write | Require approval |
| External write | Require approval |
| Destructive or financial | Require explicit approval every time |

An approval stores immutable arguments, user ownership, expiration, and an idempotency key.
Telegram callbacks must verify that the confirming user owns the approval. Tool execution must
remain bounded by call count, timeout, result size, and per-user rate limits.

Tool output is untrusted model input. Tools must never expose credentials, unrestricted local
paths, internal network access, or another user's data.

## Memory

Conversation continuity has three layers:

- Recent turns for immediate context
- Rolling summaries for older conversation
- Curated durable memories for preferences, relationships, goals, and important facts

Explicit `/remember` requests create memory immediately. Natural-language memory writes use the
approval-gated `remember_memory` tool. Inferred memories are opt-in, use an exact configured
structured-output model alias, and use exact user clauses plus conservative server gates. Only
high-confidence clauses that exclude sensitive categories are stored with their source message.
Users can list, inspect, correct, supersede, expire, forget, export, or disable inferred memories.
Inspection distinguishes user-confirmed records from model confidence and preserves extractor and
source-message provenance. Explicit corrections archive the contradicted record behind a typed
supersession link. Expired and superseded records remain reviewable and exportable but are excluded
from retrieval and approval continuation; explicit repetition reactivates expired content.

Personality settings remain separate from inferred memories. Start retrieval with SQLite FTS5
and structured filters. Add embeddings only if lexical retrieval is demonstrably insufficient.
The initial implementation injects at most five relevant memories within a dedicated context budget,
pins that selection across approval continuation, and runs durable extraction under `App`
supervision. Contradiction handling is intentionally explicit rather than semantic: the assistant or
user must identify the exact owned record being replaced. Rolling conversation summaries remain
separate from durable memory: a supervised exact-alias worker incrementally summarizes older
completed exchanges, retains recent messages verbatim, and pins the selected summary snapshot to the
invocation for approval continuation.

## Companion Behavior

Companion behavior is explicit per-user state, not inferred memory. The initial preset profiles are
`balanced`, `warm`, and `direct`; `balanced` preserves the original concise system prompt. A bounded
temporary low-energy mode adds a gentle-response policy and suppresses proactive check-ins until it
expires. Behavior policy is resolved through the shared conversation service so every interactive
transport receives the same prompt contract. No sentiment classifier silently changes these settings.

## Scheduling And Proactivity

Reminders and deterministic recurring notifications remain separate domains while sharing the
delivery outbox. Automations currently support daily and selected-weekday recurrence at one local
wall time. They retain the creation timezone and local-time intent, coalesce downtime, and require
explicit handling of ambiguous or nonexistent DST occurrences.

The proactive run domain now provides a second executable shape, but its model leases and policy
gates differ enough from deterministic recurrence that no generic job table has been extracted. A
later shared model may use:

- `schedules` for timing and recurrence definitions
- `jobs` for concrete executable work
- `job_attempts` for outcomes and retry history
- `outbox` for durable channel delivery

Autonomous routines now add a third deliberately narrow shape: user-owned daily or selected-weekday
goals, one immutable todo snapshot and model alias per occurrence, at most two model requests around
one tool round of at most two calls, durable claim recovery, bounded transient retries, and outbox
delivery. Reads execute automatically. Write and destructive calls become immutable owner-scoped
action proposals with 24-hour decisions, durable execution claims, rate-limit-only retries, explicit
unknown outcomes, content-free 90-day events, and status-only terminal notifications through the
shared delivery outbox. Telegram routine deliveries add bounded native approve/reject controls that
map back to the shared command boundary; financial and source-bound memory tools remain excluded.
Each user may keep five non-cancelled routines, ten undecided actions, and only one
nonterminal run per routine. Pause, resume, cancel, DST handling, owner isolation, and portable
definition restore reuse the established boundaries. No unattended write can execute.

Generic jobs, cron/RRULE expressions, high-frequency schedules, automation editing, multi-step agent
loops, unattended writes, and unrestricted model-driven runs remain deferred.

Proactive check-ins are opt-in and bounded by per-user overnight-capable quiet hours, local-day
initiation limits, six-hour minimum spacing, snooze or disable controls, one nonterminal run per user,
and one initiation per todo revision. Deterministic relevance admits only overdue medium/high todos
or high-priority todos due within 24 hours. Runs retain an inspectable reason and invocation metadata;
the static tool-free generation request cannot create schedules or authorize delivery. Policy and
the exact todo revision are rechecked before durable enqueue.

## Initial Integrations

### Web Search

- Read-only and automatic
- Provider behind a small adapter
- URL validation, SSRF protection, timeouts, result limits, and citations
- Retrieved content treated as untrusted

### Markdown Vault

- One configured root per user
- Read-only indexing and retrieval first
- Canonical path checks and symlink-escape prevention
- Writes require approval and atomic file replacement

### Google Calendar

- Per-user OAuth
- Read-only scopes first
- Refresh tokens encrypted with a deployment master key
- Event creation and modification require approval
- Added after HTTPS deployment supports a reliable OAuth callback

## Runtime

`App` is the central supervisor for Telegram, HTTP, reminder queuing, automation materialization,
autonomous routine generation, proactive generation, outbox delivery, memory extraction, and
coordinated shutdown. As workers are
added, it should also supervise:

- Telegram dispatch
- HTTP ingress
- Scheduled jobs
- Outbox delivery
- Memory summarization
- Document indexing
- OAuth callbacks

One cancellation mechanism should stop ingress, allow in-flight work to finish, await workers,
and close the database connection. Durable work belongs in SQLite rather than in-memory channels.

SQLite WAL is the expected production database for a single process and modest user count.
Reassess PostgreSQL only for multiple application instances or sustained write contention.
Persistence uses one SeaORM connection and transaction API shared by all stores and workers, with
database initialization and migrations behind the same boundary. Terminal inbox, API tokens, web
usage, identity, model catalog, reminders, todos, automations, proactive runs, conversations, memory, and todo
notifications and reminder writes share an immediate transaction; automation scheduling and its
outbox insertion also commit together. Delivery enqueue, claims, recovery, and completion run
through SeaORM transactions. Proactive claims, retries, policy updates, and outbox writes also share
SeaORM transactions. Database-specific SQL for FTS5 and atomic
scheduler, outbox, or cross-domain state transitions runs through SeaORM and stays inside store
modules. No other application code should depend directly on SQLx after the migration.

## Security And Operations

- Never log conversations, reminder contents, tool arguments, credentials, or provider bodies.
- Include safe user, conversation, job, and trace identifiers in structured logs.
- Encrypt integration credentials at rest with a deployment-provided key.
- Hash invitation codes and make them short-lived and single-use.
- Record approval and tool execution audit events without sensitive payloads.
- Back up SQLite consistently and test restoration.
- Support user data export, retention controls, and account deletion.

Portable user archives now cover settings, conversations and summaries, memories, reminders, todos,
and automations with strict size/schema validation, destination-owner ID remapping, atomic
replace-on-restore semantics, and durable idempotency receipts. Confirmed account deletion revokes
credentials through complete ownership cascades while preserving the last administrator. Separate
operator commands create consistent SQLite snapshots and validate integrity and exact migrations
before atomic restoration.

Approval execution now has durable claims, bounded retry waits for explicit pre-execution rate
limits, duplicate-claim prevention, restart recovery, and terminal unknown-outcome handling for
interrupted or timed-out dispatches. Append-only audit events retain only operational identifiers,
decision provenance, transitions, attempts, safe failure classes, and timestamps. Owner and
administrator views are capped at 30 days and 100 rows, while records are pruned after 90 days.

## Delivery Phases

### Phase 1: Multi-User Identity

- Add users, Telegram identities, settings, and administrator invitations.
- Make timezone, quiet hours, and proactive limits user-scoped.
- Backfill existing reminders to the configured administrator.
- Add strict cross-user isolation tests.

### Phase 2: Multi-Provider Model Gateway

- Add provider-neutral messages, content parts, tool calls, responses, usage, and errors.
- Add the model catalog with static aliases and explicit capabilities.
- Add OpenRouter and local OpenAI-compatible adapters.
- Enforce no application-level fallback and OpenRouter's no-data-collection policy.
- Add per-user model selection and administrator-configured background model aliases.
- Add provider conformance, capability, routing, and error-redaction tests.

### Phase 3: Persistent Conversation

- Store conversations and messages.
- Build multi-turn context with explicit token and history limits.
- Add history deletion and export foundations.

The initial implementation keeps one active resumable conversation per user and private Telegram
chat. It uses required model limits, a conservative provider-neutral token estimate, a 40-message
history cap, complete-turn selection, and explicit hard deletion and JSON export. Model selection is
resolved and pinned per turn. Responses are persisted before delivery; durable delivery retries
remain part of the later outbox phase.

### Phase 4: Native Tools And Approvals

- Add native tool-call request and response support.
- Build the registry, schema validation, bounded execution loop, and audit records.
- Add immutable approvals with Telegram approve and reject callbacks.
- Detect models that do not support tool calls.

The approval executor is resumable through durable per-attempt claims and the original idempotency
key. It never automatically replays an interrupted dispatch, records `outcome_unknown` instead, and
exposes bounded content-free owner and administrator audit views.

### Phase 5: Reminder Tools

- Make natural-language reminder scheduling the first approval-gated write tool.
- Add list and cancel commands and tools.
- Preserve per-user ownership and DST clarification.

### Phase 5.5: Shared Commands And Operational API

- Extract one command catalog, parser, executor, typed outcomes, and neutral presentation data.
- Keep Telegram as a thin adapter over the shared application services.
- Add personal expiring bearer tokens and a versioned authenticated HTTP API.
- Add an HTTP-only standalone CLI with safe artifact handling and stable exit classes.
- Enforce identity-scoped request idempotency and preserve originating reminder destinations across
  transport-independent approval decisions.

### Phase 6: Companion Memory

- Add explicit memory commands, exports, correction, and hard-forget controls.
- Add bounded owner-scoped FTS retrieval and invocation-pinned context.
- Add approval-gated natural-language writes and opt-in conservative background inference.
- Add owner-scoped rolling conversation summaries with durable bounded jobs, strict structured
  output, restart recovery, invocation snapshots, exports, and deletion cascades.

### Phase 7: User Todos

- Add status, priority, notes, due dates, and completion history.
- Link optional due notifications without merging todos and reminders.
- Add list, filter, complete, reopen, and cancel operations.
- Store fixed UTC due instants and append-only status transitions in owner-scoped todo tables.
- Reuse reminders through a narrow owner-scoped link; completing or cancelling atomically cancels
  pending notification delivery, while reopening leaves notification disabled.
- Keep reminders as the notification source and defer shared job extraction until a second scheduled
  domain exists.

### Phase 8: Web Search

- Add a safe read-only web search and fetch tool.
- Return citations and enforce per-user limits.

### Phase 9: Shared Scheduling

- Extract durable jobs and attempts after the second scheduled use case exists.
- Add recurring automations and bounded proactive check-ins.
- Add a shared delivery outbox.

Reminder, deterministic recurring automation, and proactive check-in notifications now use the
shared delivery slice:
transactional outbox enqueue, append-only attempt history, leased random-token claims, bounded
exponential retries, stale-claim recovery, and supervised transport-neutral delivery. Automations
retain timezone and wall-time intent, materialize immutable occurrences, coalesce missed runs, and
stop for explicit DST resolution or terminal delivery failure. Proactive runs use separate strict
five-attempt model leases, deterministic todo eligibility, per-user policy controls, revision
rechecks, structured tool-free generation, and the same typed outbox. Generic jobs and attempts,
cron/RRULE expressions, editing, high-frequency schedules, and unrestricted autonomous runs remain
deferred until their common shape is demonstrated.

### Phase 10: Markdown Vault

- Add per-user vault roots, indexing, and read-only search.
- Add approval-gated writes after read behavior is stable.

### Phase 11: Deployment And Calendar

- Add always-on deployment, HTTPS, backups, and health checks.
- Add Google OAuth and encrypted per-user credentials.
- Add calendar reads, followed by approval-gated writes.

### Phase 12: Operational Interfaces

- Add a default full-screen TUI for conversations, todos, schedules, approvals, memory, status, and
  a durable terminal notification inbox.
- Support headless operation and authenticated single-client local TUI reattachment.
- Add metrics, audit views, retention controls, and account administration.

## Deferred Decisions

Choose these when their phase begins:

- Web search provider
- Per-user Markdown vault path provisioning
- Public hostname and Google OAuth callback deployment
- Conversation and document retention defaults
- Additional native provider adapters beyond OpenRouter and OpenAI-compatible endpoints
- User-provided provider credentials and endpoints
- The measured threshold for moving from FTS5 to embeddings
- The measured threshold for moving from SQLite to PostgreSQL
