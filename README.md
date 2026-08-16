# Assistant Maxxing

## Configuration

Copy the variable names from `.env.example` into `.env`. Every configured model must declare its
real `LLM_CONTEXT_WINDOW` and `LLM_MAX_OUTPUT_TOKENS`; startup rejects missing or inconsistent
limits. Administrator-created aliases require the same limits through `/model_add`.

`LLM_CAPABILITIES` is a comma-separated list such as `text,tools,parallel_tools`. Tool schemas are
only sent when the selected model declares `tools`; declare `parallel_tools` only when the provider
supports multiple calls in one assistant response.

## Conversations

Text messages are persisted and recent complete turns are included within the selected model's
context window. A user has one active conversation shared across every linked transport. Telegram
is currently the only production adapter; HTTP and CLI adapters remain follow-up work.
Conversation commands are:

- `/new` archives the current conversation and starts a new one.
- `/history` lists the ten most recent conversations.
- `/history_open <conversation-id>` resumes an owned conversation.
- `/history_delete <conversation-id|current> confirm` permanently deletes history.
- `/history_export <conversation-id|all>` sends a size-bounded JSON export.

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

Transport adapters authenticate principals and map requests into `ApplicationServices`. The core
owns authorization, shared conversation locking, approvals, models, and reminders; Telegram-only
parsing, formatting, keyboards, and delivery errors remain in the Telegram adapter. Inbound event
IDs are namespaced by transport and scope, and replaying an ID with a different payload is rejected.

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
