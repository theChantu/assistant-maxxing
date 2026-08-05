# Assistant Maxxing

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
