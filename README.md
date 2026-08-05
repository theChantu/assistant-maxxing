# Assistant Maxxing

## Configuration

Copy the variable names from `.env.example` into `.env`. Every configured model must declare its
real `LLM_CONTEXT_WINDOW` and `LLM_MAX_OUTPUT_TOKENS`; startup rejects missing or inconsistent
limits. Administrator-created aliases require the same limits through `/model_add`.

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
