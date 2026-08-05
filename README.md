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
context window. Conversation commands are:

- `/new` archives the current conversation and starts a new one.
- `/history` lists the ten most recent conversations.
- `/history_open <conversation-id>` resumes an owned conversation.
- `/history_delete <conversation-id|current> confirm` permanently deletes history.
- `/history_export <conversation-id|all>` sends a size-bounded JSON export.

Model selection applies per turn, so changing `/model` affects subsequent messages without changing
stored history. Responses are committed before Telegram delivery. Delivery retries remain deferred
until the durable outbox milestone.

## Tools And Approvals

The initial `current_time` tool runs automatically in the user's configured timezone. Tool calls
are persisted and bounded to four model rounds, eight calls per turn, and four calls per parallel
batch. Write-capable tools require an immutable, user-owned approval before execution.

- `/approvals` lists actions waiting for approval.
- `/approve <approval-id>` approves an action.
- `/reject <approval-id>` rejects an action.

Approval prompts also include inline Approve and Reject buttons. Approvals expire after 30 minutes;
pending approvals block new messages and conversation lifecycle changes until decided or expired.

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
