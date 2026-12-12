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

Follow-ups let the assistant check in after something the owner said matters to them, such as an
interview. The assistant only proposes them; each is saved through an approval card that names the
event and time, and is asked at most once through the proactive check-in policy. The assistant is
shown the check-ins it sent in the last day so it understands a reply to one.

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
and one initiation per todo revision or follow-up. Deterministic relevance admits owner-approved
follow-ups whose time has come (within 48 hours, after which they expire), then overdue medium/high
todos or high-priority todos due within 24 hours. Runs retain an inspectable reason and invocation metadata;
the static tool-free generation request cannot create schedules or authorize delivery. Policy and
the exact todo revision or the follow-up's scheduled status are rechecked before durable enqueue.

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
- Read-only scopes for interactive use
- Refresh tokens encrypted with a deployment master key
- Calendar data is unavailable to autonomous routines and the game companion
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
- Support interactive calendar reads only.

### Phase 12: Operational Interfaces

- Add a default full-screen TUI for conversations, todos, schedules, approvals, memory, status, and
  a durable terminal notification inbox.
- Support headless operation and authenticated single-client local TUI reattachment.
- Add metrics, audit views, retention controls, and account administration.

## Direction: Companion First

The assistant is first a companion: a consistent personality that remembers what matters to its
owner, notices how they are doing, and follows up warmly. Tasks, projects, and routines support that
relationship rather than define it. The phases below come before the remaining assistant work in
Phases 16–19, starting with a refactor so each companion feature lands as one self-contained module.

Channels stay as they are. There is one shared conversation across the terminal, Telegram, and HTTP.
A reply goes only to the channel the message came from, and proactive messages go to the chosen
delivery target.

### Phase 20: Feature Modules

**Status: implemented.** Features own their command specs, handlers and presentation; their tools,
each declaring whether routines may use it; their context sections; and their part of the portable
archive, as an archive section with its records, checks, export and restore, listed once in
`user_data/sections.rs`. One application context builds every store, and the shared application
services hold that context rather than copies of its stores.

Today a new feature touches about ten central files. This phase makes each feature own its pieces in
its folder, so the companion phases below each add one module. There are no behaviour changes:
command names, tool names, and every user-visible string stay the same.

- **Commands:** each feature declares its command specs with their own parse functions, its command
  enum, its handlers, and its presentation. The central parser and executor become dispatchers.
- **Tools:** each feature lists its tools. Whether a routine may use a tool is declared on the tool
  and defaults to never, instead of a hand-kept allow list.
- **Context sections:** what the model sees beyond the persona (project, recent check-ins, skills,
  and later the companion's self and mood) comes from small context sections.
- **Wiring and export:** one application context builds every store once. Each feature exports,
  validates, and restores its own part of the portable archive.
- **Acceptance:** all existing tests pass unchanged apart from module paths. A new feature needs only
  its folder plus one line in each feature list.

### Phase 21: A Companion with a Self

**Status: implemented.** An owner-edited name, traits, interests, and "about me" / "about you"
notes, sent after the persona when set. The companion proposes note changes through an approval
card showing old and new text. Every change is a revision with its source, so history, rollback,
undo, and export and restore cover it. The name appears in replies, the terminal header,
deliveries, and the Telegram bot name. Covered by tests against a scripted model; not yet checked
live.

- Give the companion an owner-editable identity: a name, a few traits, and interests. Keep a short,
  always-present "about you / about me" block that the companion may propose updates to; each update
  needs owner approval and keeps provenance.
- **Acceptance:** a renamed companion uses its new name on every channel. A proposed change to
  "about you" is never saved without approval, and can be inspected and undone.

### Phase 22: Shared Moments and Mood

**Status: implemented.** `/moment` and `/mood` with windows, `recall_moments`, and approval-gated
`save_moment` and `log_mood`. The recent-moments section shows the last two weeks' moments as data.
A fixed rule decides a hard week (no model call, no notes sent): the model then gets one line asking
it to be gentle, todo nudges wait, check-ins are capped at one a day and worded gently, and the
owner is never told why. Follow-up check-ins carry related moments. Both are part of export and
restore. Decided with the owner: no proactive "how are you?" check-ins for now, and there is no
tool to read mood back. Covered by tests against a scripted model; not yet checked live.

- Let the owner (or the companion, with approval) keep moments worth remembering and a light mood
  check-in. Follow-ups and check-ins can refer back to them. Mood data is private, exportable, and
  deletable, and is never used to pressure the owner.
- **Acceptance:** "remember the hike with Sam" can be recalled weeks later with its date. A low-mood
  week softens proactive check-ins without the companion stating why unless asked.

### Phase 23: Smarter Recall

**Status: implemented.** `bge-small-en-v1.5` runs locally through ONNX Runtime; a background
worker embeds memories, moments and messages, and each search fuses FTS5 or phrase matches with
matches by meaning above a similarity floor of 0.6. On `evals/recall-suite.json` it found 25 of 29
paraphrases against 4 by keyword, with no keyword regression and one more wrong result on
no-answer questions, so `RECALL=hybrid` is the default. Message vectors live in a sqlite-vec
`vec0` table: at 100,000 messages a history search by meaning takes 115 ms instead of 1.8 s.
sqlite-vec is pre-1.0 and searches exhaustively; if history outgrows that, its approximate
indexes are the next step.

- Add local embeddings alongside FTS5 for memories, moments, and conversation search. Measure the
  recall gain on a fixed set of evaluation questions before making it the default.
- **Acceptance:** paraphrased questions find the right memory where keyword search misses it, with
  no data leaving the machine.

### Phase 24: Voice and Images

**Status: implemented.** `/media` lets each owner choose a vision alias and a transcription model
on an OpenAI-compatible source; both start off. Telegram photos become `[Photo: description]` plus
the caption, and voice notes become `[Voice note] transcript`, with `🎙 Heard` shown above the reply
and on approval cards. Uncertain transcripts wait for Send it / Discard. No image or audio is
stored. A possible follow-up is local transcription (whisper.cpp or ONNX Whisper) for owners who
don't want audio to leave the machine. Not yet checked live on Telegram.

- Accept Telegram voice notes and photos. Transcribe voice before acting, and show uncertain
  transcriptions before any action. Describe images with a capable model only when the owner sends
  them.
- **Acceptance:** a voice note that asks for a reminder shows the transcription in the approval card.
  An image is never stored or sent to a model the owner has not allowed.

## Planned Assistant Work: Projects You Can Return To

After a week away, an owner should be able to open a project, see what was decided, inspect the
evidence, and pick up unfinished work. The following phases are planned capabilities. They apply
to the personal assistant; the game companion has no access to tools, memories, history, calendar
data, or arbitrary gameplay mutations.

### Phase 13: Search Conversations and Resume Projects

**Status: implemented.** Conversations attach to projects; history search filters by phrase,
project, and local dates and opens the surrounding exchange. Owner-approved project notes
(decisions, suggestions, disagreements, open questions) cite their source messages, settle earlier
notes, and drive the catch-up; statuses are derived, so deleting a source withdraws what it
established. The acceptance case is covered by tests against a scripted model; it has not yet been
checked with a live model.

- Search owned conversations by phrase, project, and date. Return bounded, dated excerpts that open
  the original exchange. Treat retrieved messages as quoted evidence rather than instructions.
- Add “Where did we leave off?” to Projects. Distinguish confirmed decisions, suggestions,
  disagreements, and open questions. Read current todo status from the todo record itself.
- **Acceptance:** for an apartment shortlist with a rejected suggestion and a changed decision,
  cite both exchanges and identify the current decision. Deleted sources disappear from search and
  cannot substantiate a later catch-up. Another owner cannot find or open either exchange.

### Phase 14: Correct the Assistant in Context

**Status: implemented.** A memory attached to a project applies only in that project's
conversations; `remember_memory` proposes general or project scope with a card that says where the
memory will apply, and a correction to one answer saves nothing. `/project resume` returns to a
project, `/memory why` and `why_memories` show why each memory applied to an answer, and
`/memory undo` reverses a mistaken correction. The acceptance case is covered by tests against a
scripted model; it has not yet been checked with a live model.

- Let the owner apply a correction to **this answer**, **this project**, or **general preferences**.
  Preview its scope before saving. A one-answer correction creates no reusable preference.
- Reuse memory provenance, supersession, inspection, export, and deletion. Let the owner see why a
  preference applied and undo a mistaken durable correction.
- **Acceptance:** “Parking matters only for this move” affects future comparisons in the apartment
  project, including after reopening it, without affecting another project or general preferences.

### Phase 15: Teach a Procedure by Example

**Status: implemented.** Structured proposals (inputs, steps, expected output, and capabilities
that must name existing tools), revision diffs, rollback, `SKILL.md` import and export, portable
export and restore, and routine pins that copy a revision into each queued run. The acceptance
case is covered by tests against a scripted model; it has not yet been checked with a live model.

- Turn “compare the next listing the same way” into a draft skill showing inputs, steps, expected
  output, and required capabilities. Exclude private examples unless the owner selects them.
- Support owner-approved revisions, on-demand invocation, diffs, rollback, and reviewed import and
  export. Load relevant instructions within the context budget. Skills grant no permissions.
- **Acceptance:** a taught rent, fees, and commute comparison marks missing fees as unknown.
  Editing the skill does not change the revision pinned to already queued work.

### Phase 16: Schedule Useful Work and Explain Silence

- Offer **Preview / Edit / Save / Discard** after a useful review. Show the validated schedule, time
  zone, next occurrence, destination, data scope, and notification condition. Preview has no side effects.
- Start with Friday overdue reviews. Check eligibility across all owned todos before limiting results.
  Distinguish “nothing overdue,” “sent,” “delivery pending,” and “could not check.” Add explicit
  downtime handling, bounded failure notices, and authenticated, rate-limited, idempotent webhook triggers.
- Answer “What needs me?” across projects: show outstanding decisions, failed work, and work completed
  since the selected time. Link to the underlying records, including successful quiet runs.
- **Acceptance — count and display:** with 21 overdue todos and a display limit of 20, report
  “21 overdue; showing 20.” A successful check with zero matches stays quiet.
- **Acceptance — failure:** a failed check never reports “nothing overdue.” Duplicate confirmation
  creates one routine. Preserve restart and DST handling.

### Phase 17: Connect Tools with Owner-Controlled Permissions

- Add administrator-registered MCP integrations with owner opt-in, namespaced tools, reviewed
  capabilities, bounded calls, and per-owner credentials. Unknown tools get no automatic execution
  privileges. Treat remote results as untrusted.
- Keep individual approvals as the default. Support explicit, revocable interactive grants such as
  “add todos in this project.” Bind grants to owner, project, operation, constraints, and expiry;
  recheck at execution. Model classifications cannot authorize writes. Destructive and financial
  actions never inherit grants. Unattended writes still need individual owner approval.
- **Acceptance:** a project todo grant cannot authorize a reminder, another project, another owner,
  or a routine. Expiry or revocation before dispatch prevents execution.

### Phase 18: Inspect Files and Delegate Research

- For spreadsheet questions, run approved computation in a disposable sandbox with only the selected
  files, no credentials, no network by default, and bounded time, memory, output, and artifact size.
  Never fall back to host execution. Return the calculation, relevant rows, and assumptions. Scheduled
  scripts must be reviewed, pinned, and subject to the same unattended policy as routines.
- For “compare these three options,” assign bounded, read-only questions to child workers. Share a
  total budget, cap concurrency, persist progress, propagate cancellation, and prohibit recursive
  delegation or broader access. Return one comparison with dated sources, disagreements, missing
  evidence, and costs where known.
- **Acceptance:** reproduce a spreadsheet fee calculation with missing values. Cancel a research run
  and restart: completed evidence remains attributable, missing work stays visible, and no side
  effect is replayed.

### Phase 19: Onboarding and Additional Ways to Use the Assistant

- Make terminal-only setup a complete first-run experience. Verify a model and guide the owner through
  one project, one decision lookup, and an optional routine without requiring messaging credentials.
- Extend shared services to voice input and additional requested transports. Show uncertain
  transcriptions before confirming actions. Imported memories and skills require owner review and
  retain provenance, scope, and deletion controls.
- **Acceptance:** a new owner completes the first project locally and resumes it through a linked
  transport. Unlinked identities cannot resume it. Imported instructions cannot execute or grant access.

### Milestone: Everyday commands in chat

**Status: implemented.** Use typed tools over the same owner-scoped domain
operations as slash commands. Interactive writes show the resolved target and effect for approval;
lookups and clarifications do not mutate state. Do not expose a generic command runner.

- [x] **Release 1 — Snooze reminders and create projects.** Find an owned reminder by text and
  preview its fixed local snooze time, or preview a new project's name. Both writes require approval.
- [x] **Release 2 — Manage project work.** Rename a project, or attach and detach its todos,
  reminders, memories, and routines, by naming the project in your own words. Ambiguous names
  prompt for selection; the approval names both targets and pins the owned project ID and revision.
  Today can be read in chat.
- [x] **Release 3 — Manage routines.** Inspect, pause, and create routines in chat. Preview the
  effective schedule, scope, destination, and supported delivery conditions before saving changes.
  Creation is limited to `read_only` and `internal_write` policies; every run currently reports,
  and quiet-when-empty conditions arrive with Phase 16.

Approval decisions, credential issuance, and administrator policy changes remain direct user actions.

### Milestone: Terminal UI

**Status: implemented; not yet checked live.** The terminal looks and moves like a modern coding
CLI.

- [x] The chat fills the terminal with the composer pinned to the bottom; the conversation
  scrolls with the wheel or `PgUp`/`PgDn` and holds still while scrolled up. The workspace tabs
  open on `F2`, and `Esc` returns to the chat.
- [x] Replies stream token by token from OpenAI-compatible providers and the ChatGPT backend, over
  a per-turn event stream from the runtime; the final reply stays authoritative.
- [x] Turn markers, syntax-highlighted code blocks, and aligned tables; one dark theme with a
  256-colour fallback.
- [x] A multi-line composer with cursor editing and a status line.
- [x] Motion: a spinner with a shimmering verb, smoothly revealed text, fading tool names, a
  pulsing approval card, and a sliding tab underline. Nothing animates while idle.
- [x] Windows: lists, settings, docs and models open as a centred card over the dimmed chat, with
  a filter, views, per-row actions that ask for text or confirmation when needed, and Esc
  stepping back. Commands describe their windows, so each action matches the record's current
  state. `/settings` gathers every setting; `Ctrl+K` opens a palette of every command. Windows
  ease in and out, light up under the mouse, and close on a click outside.
- **Acceptance:** in Windows Terminal and a 256-colour terminal, a long reply streams smoothly and
  can be scrolled back while it streams; resizing mid-stream keeps the composer in place; idle CPU
  stays near zero. A todo completed from its window refreshes the list without touching the chat,
  and a list stays usable while a reply streams.

### Delivery and Verification

**Budgets:** Interactive turns allow at most four model rounds and eight tool calls. Routine runs
retain their separate limits of two model requests and two tool calls. Skills and MCP tools inherit
the invoking task’s limits: a tool-based skill lookup or MCP call counts as a tool call; skill
instructions supplied directly consume context space without counting as a call. Delegated workers
share the parent’s remaining budget. Reserve capacity before dispatch so concurrent workers cannot
spend the same allowance. On exhaustion, return the evidence gathered and mark the result incomplete,
never as an all-clear. Evaluate any proposed increase against a concrete task before changing a limit.

Search provides evidence for catch-up. Scoped corrections and skills can develop alongside routine
previews. Enforce integration permissions before enabling side effects. Read-only research workers
can use existing tools independently of sandboxed computation. Test onboarding throughout.

Use shared authenticated services and preserve owner isolation, atomic transitions, idempotency,
bounded retries, restart recovery, terminal unknown outcomes, export/deletion, and content-free
telemetry. Cover non-trivial logic with unit tests; exercise duplicate requests, cancellation,
partial failure, and cross-owner access with synthetic fixtures. Measure whether an owner can recover
a decision, correct its scope, repeat a taught workflow, and explain a quiet run without opening logs.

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
