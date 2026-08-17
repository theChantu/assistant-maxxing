# Assistant Maxxing

## Configuration

Copy the variable names from `.env.example` into `.env`. Every configured model must declare its
real `LLM_CONTEXT_WINDOW` and `LLM_MAX_OUTPUT_TOKENS`; startup rejects missing or inconsistent
limits. Administrator-created aliases require the same limits through `/model_add`.

`LLM_CAPABILITIES` is a comma-separated list such as `text,tools,parallel_tools`. Tool schemas are
only sent when the selected model declares `tools`; declare `parallel_tools` only when the provider
supports multiple calls in one assistant response.

`MEMORY_MODEL_ALIAS` optionally selects the exact administrator-approved model used for inferred
memory extraction. The alias must be enabled and declare `structured_output`. No inference model is
selected automatically, and inference cannot be enabled when this setting is absent or invalid.

## Conversations

Text messages are persisted and recent complete turns are included within the selected model's
context window. A user has one active conversation shared across every linked transport. Telegram
and HTTP execute the same command catalog and application services. The standalone CLI is an HTTP
client and never opens SQLite directly.
Conversation commands are:

- `/new` archives the current conversation and starts a new one.
- `/history` lists the ten most recent conversations.
- `/history_open <conversation-id>` resumes an owned conversation.
- `/history_delete <conversation-id|current> confirm` permanently deletes history.
- `/history_export [conversation-id|all]` sends a size-bounded JSON export; no target exports all.

Model selection applies per turn, so changing `/model` affects subsequent messages without changing
stored history. Responses are committed before Telegram delivery. Delivery retries remain deferred
until the durable outbox milestone.

## Tools And Approvals

The `current_time` and `list_reminders` tools run automatically. Scheduling and natural-language
cancellation require immutable, user-owned approvals. Tool calls are persisted and bounded to four
model rounds, eight calls per turn, and four calls per parallel batch.

- `/approvals` lists actions waiting for approval.
- `/approve <approval-id>` approves an action.
- `/reject <approval-id>` rejects an action.

Approval prompts also include inline Approve and Reject buttons. Approvals expire after 30 minutes;
pending approvals block new messages and conversation lifecycle changes until decided or expired.
An approval may be decided through any linked identity. Tool execution always uses the originating
turn's persisted timezone and delivery target; the deciding transport cannot redirect reminders.
Until a durable response outbox exists, continuation replies are returned synchronously to the
adapter that decided the approval.

The `remember_memory` internal-write tool is available to tool-capable models when a user explicitly
asks in natural language to remember something. It always requires approval. The direct `/remember`
command is already an explicit user action and writes immediately without invoking a model.

## Memory

Durable memories are isolated per user and shared across linked Telegram, HTTP, and CLI identities.
Relevant records are retrieved with owner-scoped SQLite FTS5 and added to future model requests as
bounded JSON data, not instructions. At most five memories and 1,024 conservatively estimated input
tokens are included, before older conversation history. Models without tool support still receive
retrieved memory context.

Memory commands are:

- `/remember <text>` immediately stores an explicit memory.
- `/memories [all|explicit|inferred]` lists recent memories.
- `/memory_show <id>` shows content and safe provenance.
- `/memory_edit <id> <replacement>` corrects a memory and promotes inferred content to explicit.
- `/memory_forget <id> confirm` permanently deletes a memory.
- `/memory_export [id|all]` returns a size-bounded JSON export; no target exports all.
- `/memory_inference [on|off]` displays or changes automatic inference.

Inference is off by default and requires `MEMORY_MODEL_ALIAS`. Successful opted-in turns enqueue
durable extraction work; enabling inference does not backfill earlier conversations. The configured
model sees only the current user message and must return strict structured output. Inference uses
exact user clauses plus conservative server gates to retain only high-confidence, non-sensitive
preferences, relationships, goals, or narrowly allowed facts. Credentials and private-key material
are rejected. Health, financial, precise-location, legal, sexual, political, religious, biometric,
race, and ethnicity data are excluded from automatic inference. Explicit memories remain
user-controlled, but credentials should never be stored.

Turning inference off cancels pending extraction and excludes existing inferred records from
automatic retrieval while retaining them for review and export. Inferred memories are deleted when
their source conversation is permanently deleted. Explicit and user-corrected memories survive
history deletion. Forgetting is a hard delete without a suppression tombstone, so a fact stated in a
later message may be inferred again. Rolling conversation summaries, contradiction handling, and
memory expiration remain deferred.

## Reminders

Reminder times use the user's configured IANA timezone. Ambiguous daylight-saving transitions must
be clarified with an explicit UTC offset; nonexistent local times are never shifted automatically.
If a reminder becomes due while awaiting approval, scheduling fails instead of sending it
immediately.

- `/reminders` lists active reminders.
- `/reminders all` includes bounded delivered and cancelled history.
- `/reminder_cancel <reminder-id> confirm` directly cancels a pending reminder.
- `/timezone` displays the current timezone.
- `/timezone <IANA-name>` updates the timezone used for future reminders.

Reminders for disabled users remain stored but are paused until the account becomes active again.
Delivery is at least once: a process failure after Telegram accepts a reminder but before the local
delivery record is committed can cause a duplicate notification. An interrupted approved write is
not retried automatically; use `/reminders` to verify whether the reminder was created.
Reminder destinations are stored as neutral transport/address pairs and remain bound to the
transport where the creating turn originated.

## Architecture

Transport adapters authenticate principals and map input through the shared command parser and
executor into `ApplicationServices`. The core owns authorization, shared conversation locking,
approvals, models, memories, and reminders. Telegram retains only onboarding, bot-target parsing,
inline keyboards, document delivery, and provider errors; HTTP owns bearer authentication and
versioned JSON; the CLI owns terminal output and local artifact writes.

Inbound operation IDs are namespaced by transport and identity. HTTP requires an
`Idempotency-Key` on every execution. Reads may be replayed, conversation turns reuse their durable
turn result, and successful mutations consume the key at most once. Reusing a key for changed input
is rejected. Approval decisions may cross linked transports, but reminder delivery remains bound to
the owned Telegram destination selected when the originating turn began.

## API Tokens

An active user can manage personal API credentials from Telegram:

- `/api_token_create <label>` creates a token and displays its secret once.
- `/api_tokens` lists token metadata without secrets.
- `/api_token_revoke <id> confirm` revokes a token.

Tokens expire after 90 days and each user may have at most five active tokens. Credentials use the
form `amx_v1.<id>.<secret>`; only a SHA-256 secret hash is stored. Treat the displayed value as a
password and revoke it if exposed.

## HTTP API

The server listens on `HTTP_BIND_ADDRESS`, defaulting to `127.0.0.1:3000`. Public health endpoints
are `GET /health/live` and `GET /health/ready`. Version 1 bearer-authenticated endpoints are:

- `GET /api/v1/me`
- `GET /api/v1/commands`
- `POST /api/v1/execute`

Execution accepts at most 64 KiB of JSON and requires `Content-Type: application/json` plus one
printable ASCII `Idempotency-Key` of at most 128 characters. The optional delivery transport is
currently limited to an owned linked Telegram identity.

```powershell
$headers = @{
    Authorization = "Bearer $env:ASSISTANT_API_TOKEN"
    "Idempotency-Key" = [guid]::NewGuid().ToString()
}
$body = @{ input = "/timezone"; delivery_transport = "telegram" } | ConvertTo-Json
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:3000/api/v1/execute `
    -Headers $headers -ContentType application/json -Body $body
```

Protected responses include `Cache-Control: no-store`. Errors use stable JSON codes and HTTP
statuses; authentication failures deliberately do not distinguish malformed, expired, revoked, or
disabled credentials. The built-in listener does not terminate TLS. Keep it on loopback or place it
behind a correctly configured HTTPS reverse proxy before exposing it to a network.

## CLI

Set `ASSISTANT_API_TOKEN` to a token created in Telegram. `ASSISTANT_API_URL` defaults to
`http://127.0.0.1:3000` and may include a deployment base path.

```powershell
$env:ASSISTANT_API_TOKEN = "amx_v1.<id>.<secret>"
cargo run --bin assistant-cli -- me
cargo run --bin assistant-cli -- commands
cargo run --bin assistant-cli -- exec /timezone
cargo run --bin assistant-cli -- exec --idempotency-key retry-1 "hello"
cargo run --bin assistant-cli -- chat
```

`exec` generates a fresh idempotency key unless `--idempotency-key` is supplied for a deliberate
retry. `chat` sends one line per request and exits on EOF or `/quit`. Returned artifacts use a
sanitized server filename by default; `--output <path>` selects a path and `--force` is required to
overwrite an existing file. API responses are capped at 15 MiB. Exit codes distinguish unexpected,
local-input, authentication, conflict, and availability failures.

## Model Selection

Users can manage their model choice with these Telegram commands:

- `/models` lists enabled administrator-approved aliases and marks the current and default models.
- `/model <alias>` pins an exact, case-sensitive alias for the user.
- `/model_reset` removes the override and follows the administrator default again.

If an explicitly selected model is disabled, the assistant does not silently fall back. The user
must select another available alias or reset their selection.

Administrators can inspect provider details with `/providers` and the detailed model catalog with
`/model_catalog`. Provider and model mutation commands remain administrator-only.

## Development

Reset the local SQLite database and apply all migrations:

```powershell
pwsh -File .\scripts\reset-db.ps1
```

The command permanently deletes the selected database, uses `DATABASE_URL` when set, and otherwise
resets `sqlite://assistant.db`. For safety, it accepts only `.db` paths inside this repository. The
application must be stopped first.

Regenerate checked SQLx query metadata after changing migrations or compile-time queries:

```powershell
cargo sqlx prepare --workspace -- --all-targets
```
