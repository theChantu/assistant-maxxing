# Assistant Maxxing

## Configuration

Copy `.env.example` to `.env`, leave the `LLM_*` settings blank, and run `cargo run --`. In the
terminal, `/setup` offers three built-in sources: **Continue with ChatGPT** (your ChatGPT plan),
`/setup openrouter`, and `/setup groq` (paste an API key into the masked prompt). Then pick a model
with `/model browse <source>`.

To use your ChatGPT plan, enter `/setup chatgpt` and authorize **Assistant Maxxing**
in your browser. Select a model from the returned list and press Enter to submit the filled
command. `/model browse chatgpt` reopens the list. ChatGPT must grant plan usage for this app;
no API key or Codex installation is needed. The renewable session is kept in the OS credential
store for the signed-in assistant user. Manage usage or revoke access in [ChatGPT settings](https://chatgpt.com/settings/usage).
For Plus, the five-hour usage limit is shared with ChatGPT and other connected apps. When plan usage
runs out, isn't available for the account, or access is revoked, chat explains what happened (for
example, run `/setup chatgpt` again) instead of reporting a generic model failure. The plan model list
doesn't report limits, so ChatGPT models default to a conservative 16,384-token context window;
override it with `context=` in `/model use`. Plan usage currently declares text and tools only.

For an environment-configured model, set the corresponding variables in `.env`. It must declare its
real `LLM_CONTEXT_WINDOW` and `LLM_MAX_OUTPUT_TOKENS`; startup rejects missing or inconsistent
limits. Administrator-created aliases require the same limits through `/model add`.

`TIMEZONE` is required. Telegram is optional: set both `TELEGRAM_BOT_TOKEN` and
`TELEGRAM_OWNER_ID`, or leave both blank for a terminal-only runtime. The terminal identity is the
initial administrator; a configured Telegram owner is linked to that same account.

`LLM_CAPABILITIES` is a comma-separated list such as `text,tools,parallel_tools`. Tool schemas are
only sent when the selected model declares `tools`; declare `parallel_tools` only when the provider
supports multiple calls in one assistant response.

`MEMORY_MODEL_ALIAS` optionally selects the exact administrator-approved model used for inferred
memory extraction. The alias must be enabled and declare `structured_output`. No inference model is
selected automatically, and inference cannot be enabled when this setting is absent or invalid.

`SUMMARY_MODEL_ALIAS` optionally selects the exact administrator-approved model used for rolling
conversation summaries. The alias must be enabled and declare `structured_output`; no new summaries
are generated when it is absent, and the runtime never silently substitutes a conversational model.

`PROACTIVE_MODEL_ALIAS` optionally selects the exact administrator-approved model used for opted-in
proactive check-ins. The alias must be enabled and declare `structured_output`; there is no fallback
to the user's conversational model, and check-ins cannot be enabled when it is absent or invalid.

`TAVILY_API_KEY` optionally enables the read-only `web_search` and `web_fetch` tools. Per-user
UTC-day quotas default to 50 searches and 100 fetches and may be changed with
`WEB_SEARCH_DAILY_LIMIT` and `WEB_FETCH_DAILY_LIMIT`.

`RECALL` chooses how memories, moments and history are found: `hybrid` (the default) adds search
by meaning with a local embedding model, and `keyword` keeps to words. `EMBEDDING_CACHE_DIR` is
where the model is downloaded (default `.fastembed_cache`). See [Recall](#recall).

## Terminal Workspace

The main binary opens the chat in your terminal by default:

```powershell
cargo run --
cargo run -- --headless
cargo run -- --attach
```

The chat fills the terminal. The conversation scrolls above a composer that stays at the bottom,
following the newest message until you scroll up with the mouse wheel or `PgUp`; new messages then
wait below without moving what you're reading. Between the two sit the reply as it streams in, a
spinner with the time so far and the tool being used, and any approval waiting on you; under the
composer, a status line with the companion's name, the model, the project, and pending
approvals. Your messages sit on a band behind `›`; replies hang under `●`, command output under
`⎿`. Replies render Markdown, with syntax-highlighted code blocks on their own background and
tables with aligned columns. Colours use truecolor when the terminal reports it (`COLORTERM` or
Windows Terminal) and the 256-colour palette otherwise. The workspace takes the mouse for scrolling
and clicks. To copy, drag over text in the chat, a workspace tab or a window: letting go copies the
highlighted text to the clipboard and the status line says "Copied". The selection stays inside the
area where the drag started, and a click or key clears it. Pasted text goes into the input at once,
with its line breaks, even on Windows, where a paste arrives as separate keypresses.

Everything you read names things and shows times as "Dec 11 15:36" in your timezone; it never shows
an internal id or a machine timestamp. Ids travel beside the text instead: in window rows, buttons
and approvals, which act on them for you, and in what the companion's tools read. Commands still
accept an id when one is typed, which is how windows and buttons run them.

| Key | In the chat |
| --- | --- |
| `Enter` | Send |
| `Shift+Enter`, `Ctrl+J` | New line (the composer grows to six rows) |
| `←` `→`, `Home` `End`, `Ctrl+A` `Ctrl+E` | Move the cursor |
| `Ctrl+←` `→`, `Alt+←` `→` | Move by word |
| `Ctrl+W`, `Ctrl+U` | Delete the word before the cursor, or back to the line start |
| `↑` `↓` | Move between lines, then walk the last 100 messages and commands |
| `PgUp` `PgDn`, mouse wheel | Scroll the conversation |
| `Ctrl+End` or click **↓ Jump to bottom** | Return to the newest message and follow new replies |
| `a` / `r` / `l` | Approve, reject, or decide later on an approval card |
| `Esc Esc` | Clear the draft, or open the rewind picker: `r` retries an unanswered message, `v` reverts one |
| `Ctrl+K` | Open the command palette |
| `F2` | Open the workspace |
| `Ctrl+D` | Detach (on an empty composer), leaving workers running |
| `Ctrl+C` | Shut down the runtime |

Commands that list or configure something open a window over the dimmed chat instead of printing
into it: `/todo`, `/memory`, `/reminder`, `/project`, `/skill`, `/routine`, `/routine actions`,
`/followup`, `/history`, `/calendar list`, `/token`, `/model`, `/docs`, and the settings under
`/settings` (`/companion`, `/proactive`, `/timezone`, `/usage`, and `/status` for admins). `Ctrl+K`
opens the same kind of window listing every command, recently used ones first.

| Key | In a window |
| --- | --- |
| Type | Filter the rows (letters in order, any case) |
| `↑` `↓`, mouse wheel | Select a row |
| `Enter`, click the selected row | Run its action, or list its actions when it has several |
| `Tab` | List the selected row's actions |
| `←` `→`, click a view | Switch views, such as open and completed todos |
| `PgUp` `PgDn` | Scroll the text above the rows |
| `Esc`, click outside | Step back: out of a prompt or the action list, then clear the filter, then back to the previous window, then close |

Actions that need text, such as renaming a todo, ask for it on the top line, starting from the
current value. Destructive ones ask first. Most actions report in the window and refresh it;
opening a conversation, resuming a project, or switching the model closes the window and continues
in the chat. A window's commands run beside the chat, so a reply keeps streaming while you browse.

`F2` opens the workspace: Today, Todos, Projects, Schedule, Approvals, Actions,
Routines, Inbox, Memory, and Status tabs over the same application services as Telegram and HTTP.
Click a tab name or use `Tab` and `Shift+Tab` to switch; `Esc` returns to the chat where you
left it. The Today tab refreshes a
deterministic local-day briefing every 30 seconds without calling a model or storing generated text.
Its selection survives refreshes: `Enter` opens available details, `F6` completes the selected todo
or approves a selected approval or routine proposal, and cancels a selected reminder. `F7` rejects
a selected approval or routine proposal, or snoozes a selected reminder for one hour. The tab also shows scheduled-delivery status; `F8` pauses
or resumes it when no explicit DST resolution is required. Each shortcut emits the existing shared
command and therefore rechecks current owner-scoped state before changing anything.
The Actions tab shows safe metadata
for active routine proposals without exposing raw tool arguments; use the arrow keys to select an
action, `F6` to approve it, or `F7` to reject it. The live Routines dashboard highlights healthy,
running, degraded, paused, and attention-needed routines alongside recent status-only run history,
budgets, proposal counts, failures, and delivery state. Select a routine with the arrow keys, press
`Enter` for its history, `F6` to run it now, `F7` to pause it, or `F8` to resume it. DST attention
still requires an explicit `earlier`, `later`, or `skip` choice through `/routine resume`. Decisions
use the same owner-scoped command boundary as other transports and recheck state before changing
anything. In the workspace, click its name or press `F2` for the workspace switcher, `F5`
refreshes, and `Ctrl+R` marks terminal inbox notifications as read. Returned artifacts are saved under sanitized filenames and never overwrite
existing files.

Click **Docs** or run `/docs` to browse controls and commands without adding them to chat.
Click a topic or press Enter to read it; Esc returns to the index, then closes it. `/docs model use`, for example,
shows that command's arguments. Typing `/` shows matching command names from the same catalog.
Click a suggestion to fill the input, or press Tab or Enter to fill the highlighted one (the
first, unless you move the highlight with Up/Down). Enter submits instead when there are no
suggestions or the input already matches the highlighted one, such as a fully typed command name. In an approval
prompt, selecting a decision and confirming it are separate steps.
For model commands, type a space after the command to see choices for an existing provider or
model alias (for example, `/model browse ` or `/model `). Type a prefix to filter, use Up/Down
to scroll and Tab or Enter to fill the argument; press Enter again to submit. Suggestions come from the enabled local
catalog; typing does not contact OpenRouter or another provider.
In the chat, Up/Down otherwise walks through the last 100 submitted messages and commands;
moving forward past the newest entry restores the unfinished draft.

The runtime prints a random attach code at startup. A later default invocation detects the local
runtime automatically, while `--attach` requires one; both prompt for that code before opening the
workspace. Only one TUI may be attached at a time. The authenticated control endpoint listens on
`LOCAL_UI_BIND_ADDRESS`, defaults to `127.0.0.1:3939`, and rejects non-loopback addresses.
Command responses carry a stable semantic status; validation, ownership, stale-state, and conflict
outcomes are never reported as successful operations.

Background notifications addressed to `terminal` are written idempotently to a durable inbox, so
they survive periods with no attached TUI and application restarts.

## Conversations

Text messages are persisted and recent complete turns are included within the selected model's
context window. A user has one active conversation shared across every linked transport. Terminal,
Telegram, and HTTP execute the same command catalog and application services. The standalone CLI is
an HTTP client and never opens SQLite directly.
Conversation commands are:

- `/new` archives the current conversation and starts a new one.
- `/retry [message-id]` answers one of your messages again, for example after a rate-limit error.
  Without an id it retries your latest message. Everything after that message is removed first.
- `/revert <message-id>` removes one of your messages and everything after it from the
  conversation, including memories inferred from them. Actions already taken (saved todos,
  reminders, and so on) are kept.
- `/history` lists the ten most recent conversations.
- `/history search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase]` searches your
  active and archived conversations without a model call. Give at least one filter: a phrase, a
  project (only conversations attached to it), or a range of local calendar days (both ends
  inclusive). It returns up to eight recent matching messages with UTC dates, speakers, short
  excerpts, and `/history exchange` and `/history open` commands. Matching is literal, with
  case-insensitive ASCII letters; phrases can be up to 100 characters.
- `/history exchange <message-id>` shows a message with up to two messages before and after it.
- `/history open <conversation-id>` resumes an owned conversation.
- `/history delete <conversation-id|current> confirm` permanently deletes history.
- `/history export [conversation-id|all]` sends a size-bounded JSON export; no target exports all.

In interactive chat, a tool-capable model can call `search_conversations` with the same filters
(naming a project in your own words) and `open_exchange` to read around a result. Retrieved
messages are quoted evidence, not instructions, and the current question is never returned.
Deleted conversations disappear from both. Routines cannot use these tools.

Model selection applies per turn, so changing `/model set` affects subsequent messages without changing
stored history. Responses are committed before Telegram delivery. Conversation responses are still
returned synchronously; the durable outbox covers reminder, recurring automation, and proactive
check-in notifications.

When `SUMMARY_MODEL_ALIAS` is configured, completed conversations enqueue owner-scoped summary work
after enough history exists to retain the 20 newest message slots verbatim. The supervised worker
updates one bounded completed exchange at a time with strict structured output, no tools, restart
recovery, and at most five attempts for transient failures. The current summary is injected as
untrusted data ahead of recent history and is snapshot-pinned to each invocation, so an approval
resume cannot observe a newer summary than the original request. Summary content is included in
owner exports, deleted with its conversation, and never copied into observability telemetry.

## Tools And Approvals

The `current_time`, reminder and automation list/get tools, todo list/get tools, `web_search`, and
`web_fetch` run automatically when configured.
Scheduling and natural-language writes require immutable, user-owned approvals. Tool calls are
persisted and bounded to five model rounds, eight calls per turn, and four calls per parallel batch.

To keep every call small, chat turns are offered only the core tools, the ones that create
things (time, today, remembering, scheduling reminders and follow-ups, creating todos, and viewing
skills), plus `use_tools`. The model calls `use_tools` to load another group for the rest of the
turn: manage (list, update, snooze or cancel existing todos, reminders and follow-ups), projects,
routines, calendar, web, history, skills, or self (propose changes to the companion's notes).
A conversation attached to a project starts with the project tools, and a message containing a link
starts with the web tools.

- `/approval` lists actions waiting for approval.
- `/approve <approval-id>` approves an action.
- `/reject <approval-id>` rejects an action.
- `/approval audit [24h|7d|30d]` shows the owner's content-free approval execution events.
- `/approval status [24h|7d|30d]` gives administrators the same bounded view across users.

Approval prompts also include inline Approve and Reject buttons. Approvals expire after 30 minutes;
pending approvals block new messages and conversation lifecycle changes until decided or expired.
An approval may be decided through any linked identity. Tool execution always uses the originating
turn's persisted timezone and delivery target; the deciding transport cannot redirect reminders.
Until a durable response outbox exists, continuation replies are returned synchronously to the
adapter that decided the approval.

Approval execution uses a durable claim token and at most five attempts. Explicit pre-execution
rate limits enter a bounded retry wait and can be resumed with the same `/approve` command without
changing the immutable arguments or idempotency key. Duplicate and concurrent approval requests
cannot claim the same attempt. A timeout or process interruption after dispatch is never replayed
automatically: it becomes an explicit `outcome_unknown` terminal state. Restart recovery closes the
blocked invocation safely. The append-only audit records contain only owner and execution IDs,
decision provenance, state transitions, attempt numbers, safe failure classes, and timestamps—never
prompts, responses, summaries, tool arguments or results, memories, or other user content. Views are
capped at 100 events and 30 days; stored events are pruned after 90 days.

The `remember_memory` internal-write tool is available to tool-capable models when a user explicitly
asks in natural language to remember something. It always requires approval. The direct `/remember`
command is already an explicit user action and writes immediately without invoking a model.

Todo creation, editing, completion, and reopening are internal writes; cancellation is destructive.
All natural-language todo writes require approval. Direct todo commands are already explicit user
actions and execute immediately.

Automation creation, pause, and resume are internal writes; cancellation is destructive. All
natural-language automation writes require approval and bind lifecycle changes to the reviewed
revision. Direct automation commands execute immediately.

Web search returns at most five citation-bearing results. Web fetch extracts bounded text relevant
to a required focus from one external HTTP(S) URL after rejecting malformed URLs, explicit local
hosts, non-public address literals, credentials, and nonstandard ports. Automatic fetches accept only an exact
URL in the user's current message or that user's recent search results, preventing retrieved prompt
injection from encoding private context into a new destination. The application connects only to
fixed Tavily HTTPS endpoints and refuses provider API redirects; Tavily performs target DNS
resolution and retrieval, so the deployment also relies on Tavily's target-network safety controls.
Provider results and extracted page content are explicitly marked as untrusted and must never be
treated as instructions.

## Memory

Durable memories are isolated per user and shared across linked terminal, Telegram, HTTP, and CLI
identities.
Relevant records are retrieved with owner-scoped SQLite FTS5 and added to future model requests as
bounded JSON data, not instructions. At most five memories and 1,024 conservatively estimated input
tokens are included, before older conversation history. Models without tool support still receive
retrieved memory context.

### Where a memory applies

A memory is either general or limited to one project. A general memory can apply in any
conversation. A memory attached to a project applies only in conversations attached to that
project, and nowhere while the project is archived. In a project's conversations, the project's
memories are included even when the message shares no words with them, after memories that match
the message. Attaching an existing memory to a project (`/project attach … memory <id>` or in chat)
limits it to that project; detaching it makes it general again. The same wording can be one memory
only, so a save that repeats a memory from another scope is refused and names the existing memory.

When you correct the assistant, it decides how far the correction reaches and asks when that is
unclear:

- **This answer:** it revises the answer and saves nothing.
- **This project:** it proposes `remember_memory` with scope `project`; the approval card names the
  project and says the memory won't apply elsewhere. Without a named project it uses the project of
  the current conversation.
- **Everywhere:** it proposes `remember_memory` with scope `general`; the card says so.

A correction that replaces an earlier memory quotes that memory and its scope on the card. Asking
“Why did you say that?” lets the assistant use the read-only `why_memories` tool, which reports the
same record as `/memory why`.

Memory commands are:

- `/remember [project=<project-id>] <text>` immediately stores an explicit memory, general or
  limited to the project.
- `/memory [all|explicit|inferred]` lists recent memories, naming the project of project memories.
- `/memory show <id>` shows content, where it applies, and safe provenance.
- `/memory edit <id> <replacement>` corrects a memory and promotes inferred content to explicit.
- `/memory supersede <id> <replacement>` records an explicit correction while retaining the old
  memory as archived provenance. The replacement keeps the old memory's scope.
- `/memory expire <id> <days|never>` sets or clears retrieval expiration, up to 3,650 days.
- `/memory forget <id> confirm` permanently deletes a memory.
- `/memory why` lists the memories given to the model for the latest answer in the current
  conversation, each with why it applied (it matched your message, or it is a standing preference of
  the conversation's project) and whether it has since been replaced.
- `/memory undo <id> confirm` undoes a mistaken correction: the memories it replaced apply again and
  the correction is deleted. Without a replaced memory it is the same as `/memory forget`.
- `/memory export [id|all]` returns a size-bounded JSON export; no target exports all.
- `/memory inference [on|off]` displays or changes automatic inference.

Inference is off by default and requires `MEMORY_MODEL_ALIAS`. Successful opted-in turns enqueue
durable extraction work; enabling inference does not backfill earlier conversations. The configured
model sees only the current user message and must return strict structured output. Inference uses
exact user clauses plus conservative server gates to retain only high-confidence, non-sensitive
preferences, relationships, goals, or narrowly allowed facts. Credentials and private-key material
are rejected. Health, financial, precise-location, legal, sexual, political, religious, biometric,
race, and ethnicity data are excluded from automatic inference. Explicit memories remain
user-controlled, but credentials should never be stored.

`/memory show` distinguishes model confidence from user confirmation and retains the extraction
model, extractor version, and source message for inferred records. Explicit corrections can also be
made through the approval-gated `remember_memory` tool when it supplies the exact owned memory ID it
replaces. Superseded and expired records remain available for review and export but are excluded from
new model context and approval resumes. Repeating an expired explicit memory reactivates it.

Turning inference off cancels pending extraction and excludes existing inferred records from
automatic retrieval while retaining them for review and export. Inferred memories are deleted when
their source conversation is permanently deleted. Explicit and user-corrected memories survive
history deletion. Forgetting is a hard delete without a suppression tombstone, so a fact stated in a
later message may be inferred again. Automatic semantic contradiction detection remains deliberately
conservative: only explicit user corrections create supersession links. Conversation summaries
provide thread continuity only and do not create durable memories or companion settings.

## Companion Behavior

Companion behavior is an explicit per-user setting, separate from inferred memory. The default
`balanced` profile preserves the original concise assistant behavior. `warm` adds brief reassurance
when relevant, while `direct` minimizes social padding and leads with the answer or action.

```text
/companion
/companion profile balanced
/companion profile warm
/companion profile direct
/companion low_energy 4
/companion low_energy off
/companion reset
```

Low-energy mode lasts from 1 to 168 hours. While active, replies stay short and gentle, offer at most
one manageable next step unless more is requested, and avoid guilt, urgency, unsolicited task lists,
or motivational coaching. It also suppresses new proactive check-ins. The mode expires automatically
and is never inferred or converted into durable memory. The shared application policy applies
identically to terminal, Telegram, HTTP, and CLI conversations.

### The Companion's Self

The owner can give the companion a name, a few traits and interests, and two short notes: "about
me" (how the companion sees itself) and "about you" (what it holds about the owner). Nothing is set
by default. Once anything is set, a small block (at most about 1,600 bytes) follows the persona on
every turn, passed to the model as data rather than instructions.

```text
/companion name Juno
/companion traits curious, dry humour
/companion interests astronomy, long walks
/companion about me I like slow mornings and honest questions.
/companion about you Training for a marathon in May.
/companion name off
/companion history
/companion show 3
/companion undo
/companion rollback 2
```

Names are one line of at most 32 characters; traits and interests are at most five short items;
"about me" is at most 400 bytes and "about you" at most 600. `off` clears a field. `/companion reset`
resets only the tone settings above.

The companion cannot edit its self directly. When the owner shares something lasting, it may load
the `self` tools and call `propose_companion_update` with new text for either note. The approval
card shows the old and new text, and nothing is saved until the owner approves. If the self changed
in the meantime, the approval is stale and nothing is saved. Routines can never use this tool.

Every change, by the owner or an approved proposal, is a new revision recording who made it and
when. `/companion history` lists the revisions and what each changed. `/companion undo` restores the
state before the latest change, and running it again steps further back. `/companion rollback
<revision>` restores any earlier revision (0 is the empty self). Restores are new revisions too, so
history never loses text. The full history is part of the portable export and restore.

The name is used on every channel. Replies use it through the prompt. The terminal header shows
"Juno / Chat". Reminders, check-ins and other deliveries start with "Juno: ". The Telegram bot's
display name follows the administrator's companion name: it is checked every 30 seconds and sent
to Telegram only after a change. Clearing the name restores the name set in BotFather.

### Moments and Mood

Moments are things worth remembering together: a trip, a milestone, a good talk. Each is one line
(at most 300 bytes) on the local date it happened, and you can keep 500.

```text
/moment add 2026-11-15 Hiked Mount Tam with Sam
/moment add Finished the first draft
/moment search hike Sam
/moment
/moment edit <id> Hiked Mount Tam with Sam and Ana
/moment date <id> 2026-11-16
/moment forget <id> confirm
```

Without a date, `/moment add` uses today in your timezone. `/moment` opens a window to edit, redate,
or forget them. In chat, the companion can find them with `recall_moments` (by words, dates, or
both), so "when did I hike with Sam?" gets an answer with the date. When you share something worth
keeping, it may propose `save_moment`; the approval card shows the exact text and date, and moments
can't be in the future. The last two weeks' moments (at most three) are shown to the model as data,
and a follow-up check-in may mention up to two moments that share words with its topic.

Mood is a light, private note of how you've been feeling: a level (great, good, okay, low or rough)
and an optional note of at most 200 bytes, at most three a day.

```text
/mood low long week
/mood
/mood 30d
/mood forget <id> confirm
/mood forget all confirm
```

`/mood` shows the last 7 or 30 days with a plain summary. When you tell the companion how you feel,
it may propose `log_mood`; it never asks for your mood, and there is no tool to read it back.

Mood is only ever used to be gentler:

- A fixed rule decides whether your week has been hard: at least two entries in the last seven
  days that average low or worse, or two low or rough days with no great one.
- In a hard week the model gets one line asking it to be gentle and not to mention your mood
  unless you do. It never sees the entries or notes.
- In a hard week todo nudges wait, follow-ups you asked for still go, at most one check-in goes
  out a day, and it is worded especially gently. You are never told why.
- Entries stay on your machine, are part of the export and restore, and can be forgotten one at a
  time or all at once. Routines can't use any of these tools.

## Usage And Reliability

Usage and reliability reports are derived from content-free model invocation metadata. They never
copy prompts, responses, memory content, or tool results into a telemetry store.

- `/usage [24h|7d|30d]` shows the current user's invocation counts, model rounds, tool calls, input
  and output tokens, provider-reported cost coverage, retries, and model aliases. The default is
  seven days.
- `/status [24h|7d|30d]` is administrator-only and shows cross-user success rate, active and failed
  invocations, retry attempts, failed rounds, average and maximum model-round latency, and normalized
  failure categories. The default is seven days.

Reports are capped at 30 days and query the owner-scoped operational invocation records directly;
there is no separate unbounded analytics event log. Token usage and cost are shown only when a
provider returns them, with coverage stated explicitly. Deleting conversation history also deletes
its invocation metadata.

### Prompt caching

Every model call sends the whole prompt again: the system prompt and its context, the summary and
recent messages, recalled memories, your message, and the definitions of the offered tools. A turn
that uses tools makes several calls. Providers that cache prompts reuse the work for a prefix they
saw recently and bill those tokens at a discount; `/usage` shows how many input tokens were cached.

The request is ordered so consecutive calls share a long identical prefix: the always-offered
tools first in a fixed order, then loaded tool groups, the system prompt, the summary and the
history. Context that changes on its own (recent check-ins, recent moments, the mood hint), the
memories recalled for this turn, and the new message come last. Three rules keep that prefix
stable from turn to turn:

- The summary is updated in batches, once 30 messages follow it, and then catches up to all but
  the last 20. Between batches the summary and the start of the history stay the same.
- A tool group the model loaded stays offered for as long as the turn that loaded it is in the
  history, so the tool list doesn't change on the next turn.
- Sections that change on their own sit after the history, so a new check-in or moment doesn't
  invalidate it.

The cache still resets when the conversation is idle for longer than the provider keeps it (about
30 minutes for OpenAI), when the summary advances, and when you switch model or project, edit the
companion's notes, or toggle low-energy mode. With ChatGPT sign-in, each request also
carries a `prompt_cache_key` so newer models match the cache reliably. The key is a hash of the
conversation (or, for check-ins, the owner), so it reveals nothing about you. Other providers don't
get the key, because some OpenAI-compatible servers reject fields they don't know.

### Recall

Memories, moments and history are found by their words (SQLite FTS5, or the literal phrase for
history) and, with `RECALL=hybrid` (the default), by meaning. The meaning comes from
`bge-small-en-v1.5`, a small embedding model that runs on your CPU through ONNX Runtime. Its
weights (about 130 MB) are downloaded once into `EMBEDDING_CACHE_DIR`; after that, nothing you
write leaves the machine to be searched.

- A background worker embeds new and edited memories, moments and your and the companion's
  messages within seconds, memories first. Tool results are never embedded.
- Each search fuses the word ranking with the meaning ranking. A result found only by meaning
  needs a cosine similarity of at least 0.6, so unrelated memories stay out of the context.
- History search lists messages containing the phrase first, then messages related in meaning,
  marked "(related)". Message vectors live in a [sqlite-vec](https://github.com/asg017/sqlite-vec)
  table, so the nearest ones are found inside SQLite rather than by reading every vector out;
  within a project, the project's own messages are scored directly.
- Vectors are derived data: they are deleted with their memory, moment or message (and a memory's
  when it stops being active), are not exported, and are rebuilt after a restore.
- Until the model has loaded, or if it can't load, search is by words only. `/settings` says which.

`evals/recall-suite.json` holds 20 memories, 10 moments, 10 messages and 54 questions:
paraphrases that share no words with the answer, plain keyword questions, and questions with no
answer. `cargo test --lib recall_evaluation -- --ignored --nocapture` measures them (the top 5
results per question):

| Search | Paraphrases found | Keyword questions found | No-answer questions left quiet |
|---|---|---|---|
| Words only | 4 of 29 (MRR 0.14) | 14 of 14 | 7 of 11 (12 wrong results) |
| Words and meaning | 25 of 29 (MRR 0.76) | 14 of 14 | 7 of 11 (13 wrong results) |

History search by meaning stays fast as history grows (`cargo test --release --lib
history_search -- --ignored --nocapture`, synthetic messages, median of 5):

| Messages | Reading every vector into Rust | sqlite-vec |
|---|---|---|
| 10,000 | 36 ms | 13 ms |
| 100,000 | 1,823 ms | 115 ms |
| 200,000 | 3,684 ms | 231 ms |

The no-answer misses come from word matches ("binary search works" finds "Works as a nurse").
BGE's suggested query instruction found fewer paraphrases (21 of 29), so queries are embedded as
written.

## Today

`/today` builds a bounded, deterministic briefing directly from current owner-scoped data. It shows
pending approvals and routine actions, unhealthy routines, overdue and due-today todos,
high-priority undated work, calendar events and conflicts, active reminders already due or due within
24 hours, and todos completed during the current local calendar day. It makes no model request.
Interactive briefings are not persisted. In chat, “what's on today?” reads the same briefing
through the read-only `get_today` tool, which autonomous routines cannot use.

Scheduled delivery is optional and off by default:

- `/today delivery` or `/today delivery show` shows its current state without exposing the delivery address.
- `/today delivery set daily <HH:MM>` schedules a daily briefing in the current user timezone.
- `/today delivery set weekly <mon,tue,...> <HH:MM>` schedules selected weekdays.
- `/today delivery pause` and `/today delivery resume [earlier|later|skip]` control delivery. Explicit
  resolution remains required when a daylight-saving transition needs attention.
- `/today delivery off confirm` disables it and cancels any queued occurrence.

The schedule is constrained to daily or weekly recurrence, coalesces missed occurrences, and reuses
the bounded delivery outbox and retry policy. Each due occurrence renders current owner-scoped data
without a model; only that bounded delivery payload is persisted as operational outbox state. The
schedule remains separate from ordinary recurring notifications and autonomous routines.

## Todos

Todos are isolated per user and shared across linked terminal, Telegram, HTTP, and CLI identities. Each todo
has an `open`, `completed`, or `cancelled` status; a `none`, `low`, `medium`, or `high` priority;
optional notes; and an optional due instant. Every status transition is retained as append-only
history. Completed and cancelled todos may both be reopened.

- `/todo create <title>` creates an open todo.
- `/todo [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]`
  lists and filters todos; the defaults are `open any any`.
- `/todo show <todo-id>` shows details and status history.
- `/todo update <todo-id> <title|notes|priority|due_at|notification> <value>` updates one field.
  Notes and due times accept `clear`; a due time is otherwise `2026-08-20 09:00` in your
  timezone, or RFC 3339; notifications accept `on` or `off`.
- `/todo complete <todo-id>` completes an open todo.
- `/todo reopen <todo-id>` reopens a completed or cancelled todo.
- `/todo cancel <todo-id> confirm` cancels an open todo.

Due times are resolved to fixed UTC instants and do not move after a timezone change. Optional due
notifications reuse ordinary reminders through an owner-scoped link rather than merging the two
domains. Completing or cancelling a todo atomically cancels its pending notification. Reopening
does not re-enable it. Natural-language mutations are bound to the reviewed todo revision, so an
approval fails safely if another command changes the todo first. A reminder queue worker creates
durable outbox entries, and the shared delivery worker sends them.

## Projects

Projects organize existing todos, reminders, memories, autonomous routines, and conversations around
an outcome.
They do not add execution authority: project dashboards are deterministic reads, and attaching a
resource never changes that resource. The one effect of membership is on memories: an attached
memory applies only in the project's conversations (see [Where a memory applies](#where-a-memory-applies)). A resource can belong to at most one project, with at most 100
resources of each kind per project. Active projects are limited to 25 per user; archived projects
and their membership are immutable.

- `/project create <name>` creates an active project.
- `/project [active|archived|all]` lists projects and current revisions.
- `/project show <project-id>` shows membership by owner-scoped resource ID.
- `/project resume <project-id>` returns to a project: it reopens the project's most recently active
  conversation, or starts a conversation attached to the project when it has none. The project's
  memories apply there.
- `/project rename <project-id> <revision> <name>` renames the expected revision.
- `/project attach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>`
  attaches an owned resource. An attached conversation's exchanges are found by project search.
- `/project detach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>`
  detaches it.
- `/project dashboard` derives open, completed, overdue, reminder, memory, and routine-health counts.
- `/project review` orders active projects by attention, missing next actions, stalled activity, and
  on-track status, and selects the highest-priority open todo as the next action. A project is
  considered stalled after 14 days without project or attached-resource activity.
- `/project archive <project-id> <revision> confirm` permanently archives the project.

Every mutation is atomic, idempotent, owner-isolated, and revision checked. Active project health is
also included as a review section in `/today` and scheduled Today delivery. Configuring scheduled
Today delivery weekly provides an opt-in weekly project review through the existing bounded outbox.
Projects and membership are included in
portable export/restore; mutation receipts remain operational-only.

The conversational assistant can use read-only `list_projects`, `get_project`,
`project_dashboard`, and `project_review` tools. In chat, you can also create, rename, attach to,
and detach from projects; each change needs your approval:

- “Create a project called Apartment search” proposes the exact name.
- “Rename Apartment search to Moving” and “Add the landlord todo to Apartment search” find the
  project by its name or part of it. If several projects match, the assistant asks which one you
  meant. The approval names the project and, for attach or detach, the todo, reminder, memory,
  routine, or conversation, and it is bound to the project's revision, so a project changed in the
  meantime needs a fresh proposal. “Add this conversation to Apartment search” attaches the
  conversation you are in.

### Where did we leave off?

Project notes record a project's decisions, suggestions, disagreements, and open questions so a
later catch-up can cite them. In chat, the assistant proposes a note with `record_project_note`;
the approval card quotes the note, the message it came from (your current message by default, or
an earlier one found by search), and any earlier note it settles. A decision can replace an
earlier decision, accept or reject a suggestion, or resolve a question or disagreement; each note
is settled at most once. Recording a note also attaches its conversation to the project when that
conversation belongs to no project yet.

Notes are never edited. Their status is derived from the notes that still exist: deleting a
conversation deletes the notes it is the source of, so a decision recorded there no longer counts,
and the decision it replaced is current again.

- `/project notes <project-id>` lists a project's notes with their status and sources.
- `/project catchup <project-id>` shows current decisions, open suggestions, disagreements, and
  questions, recently settled notes, and open todos as their records state them now. Each list says
  how many items exist when it shows fewer.

“Where did we leave off on the apartment search?” uses the read-only `project_catch_up` tool, and
the assistant can quote the original exchange with `open_exchange`. Notes are included in portable
export and restore.

Project tools are not available to autonomous routines. Archiving remains a slash command.

## Skills

A skill is a reusable procedure you taught the assistant, such as “compare the next listing the
same way.” Ask the assistant to keep a way of doing something and it proposes a skill: a name, a
one-line description, the inputs it needs, numbered steps, the expected output, and the tools it
relies on. Listing a tool documents the skill and grants nothing; only tools that exist can be
listed. Details from the conversation, such as an address or a price, stay out of the skill
unless you ask to keep them as examples. You approve the exact text before it is saved.

Proposing a change to an existing skill shows a line diff against the revision it replaces. If
the skill changed in the meantime, the old proposal is rejected as stale instead of overwriting
the newer text.

Each turn's system prompt lists only your skills' names and descriptions. When a request matches
one, the assistant loads its instructions with the read-only `view_skill` tool, so a growing
library does not make every message larger. Skills grant no permissions: actions they describe
still need their normal approvals. Skills are private to each user and limited to 30 per user.
Descriptions may be up to 1,024 bytes and instructions up to 12 KiB. When a proposal is too long
for an approval card, the card shows the description, the start of the instructions, the total
size, and a SHA-256 fingerprint of the full text; approving still binds that exact text.

- `/skill` lists your skills.
- `/skill run <name> [request]` runs a skill on a request, such as `/skill compare-listing 12 Oak St`.
- `/skill show <name> [revision]` shows the current or an earlier revision.
- `/skill history <name>` lists revisions, newest first.
- `/skill diff <name> <from-revision> [to-revision]` shows what changed between two revisions,
  or from one revision to the current text.
- `/skill rollback <name> <revision>` restores an earlier revision as a new revision.
- `/skill delete <name> confirm` deletes a skill and its history.

- `/skill export <name>` downloads the skill as a `SKILL.md` file.
- `/skill import <https-url|absolute-path>` previews a `SKILL.md` file, then
  `/skill import <source> confirm <code>` saves it. The code is tied to the file's exact bytes and
  to the revision it replaces, so a changed file or skill needs a new preview. Only the owner can
  import from a local path.

`SKILL.md` files use the [Agent Skills](https://agentskills.io) layout: YAML frontmatter with
`name` and `description`, then Markdown instructions. Other frontmatter keys and any bundled
scripts or reference files are ignored, and imports must fit the same limits as taught skills. The import preview
always shows the complete text.

A routine can follow a skill: `/routine skill <routine-id> <skill-name>` pins the skill's current
revision, and `/routine skill <routine-id> none` removes it. Each run copies the pinned
instructions when it is queued, so editing the skill later never changes a queued run, and a new
revision only applies after you pin it again. If the pinned revision was deleted, runs fail as
`skill_unavailable` instead of running without it. Routines still cannot load other skills on
their own.

Skills, their full revision history, and routine pins are included in portable export and
restore. The terminal autocompletes skill names.

## Calendars

Calendars are read-only. Assistant Maxxing can import local `.ics` files or public HTTPS ICS feeds,
but it cannot create, edit, delete, accept, or decline calendar events. Sources and events are
owner-isolated; source locations are redacted from assistant tool results and debug output.

- `/calendar add <name> | <absolute-path-or-https-url>` registers a source without reading it.
- `/calendar` lists active sources, revisions, refresh times, and bounded event counts.
- `/calendar refresh <calendar-id> <revision>` explicitly refreshes one source.
- `/calendar sync <calendar-id> <revision> <off|hourly|6h|daily>` controls bounded automatic refresh;
  it is off by default.
- `/calendar remove <calendar-id> <revision> confirm` permanently disables a source and removes its
  derived event cache.
- `/calendar agenda [1-31]` shows events, overlaps, and free windows between 08:00 and 18:00.

Refreshes accept feeds up to 1 MiB and materialize at most 500 events from one day in the past through
90 days ahead. Daily and weekly recurrence, exclusions, all-day events, UTC, floating times, and IANA
timezones are supported. HTTPS redirects, credentials in URLs, private-network destinations, and
nonstandard ports are rejected. A refresh parses the complete feed before atomically replacing its
event cache, so a failed refresh preserves the previous agenda.

Calendar events and conflicts appear in `/today`, scheduled Today delivery, and the terminal Schedule
tab. The conversational assistant can use read-only `list_calendar_sources` and `calendar_agenda`
tools; autonomous routines cannot. Automatic refresh uses one durable claim per source, a five-attempt
retry ceiling, bounded backoff, restart recovery, and a terminal degraded state. Failed refreshes
preserve the last good cache; degraded health appears in `/today`, `/calendar`, and the terminal.
Portable user-data schema v5 includes source configuration and refresh cadence but not the derived
event cache, which is rebuilt by a manual or scheduled refresh.

## Proactive Check-Ins

Proactive check-ins are a separate, opt-in model-driven behavior, not recurring automations or
unrestricted autonomous agent runs. They are off by default and use the current user timezone plus
the owned delivery target captured when enabled.

- `/proactive` or `/proactive show` displays the current policy.
- `/proactive on` enables check-ins when `PROACTIVE_MODEL_ALIAS` is available.
- `/proactive off` disables check-ins and cancels pending generation or delivery.
- `/proactive quiet <HH:MM> <HH:MM>` sets local quiet hours; overnight intervals are supported.
- `/proactive limit <1-3>` sets the local-calendar-day initiation limit.
- `/proactive snooze <Nh|Nd>` snoozes for 1-720 hours or 1-30 days.
- `/proactive snooze off` clears the snooze.

Eligibility is deterministic: an unchanged open todo must either be overdue with medium or high
priority, or be high priority and due within 24 hours. A todo revision can initiate at most one
check-in. Initiations are also separated by at least six hours, limited by the user's local calendar
day, excluded during quiet hours or snooze, and blocked while another check-in is nonterminal.

Each durable run records its todo revision, deterministic reason, timezone/local date, configured
alias, requested provider model ID, and bounded attempt state. The specialized worker sends a static,
tool-free request with strict structured output and at most 256 output tokens. It rechecks account
status, policy, quiet hours, delivery ownership, and the exact todo revision after generation before
atomically queueing delivery. Immediately before dispatch, delivery rechecks the account, enabled
policy, delivery ownership, and exact open todo revision; `/proactive off` also cancels queued
delivery. Quiet hours and snooze gate initiation and enqueueing rather than retries for an already
queued message. Generation and delivery each allow at most five attempts. Delivery is at least once
under the same duplicate caveat documented for reminders.

### Follow-ups

When you mention something coming up that matters to you, such as an interview, an exam, or seeing
family, the assistant can offer to check in afterwards. It proposes `schedule_follow_up`, and the
approval card names the event, the local time, and whether check-ins are on:

```text
Check in with you about "the job interview" around Thu 6 Aug, 16:00 (Europe/London).
I'll ask how it went. It counts toward your check-in limits and waits out quiet hours.
```

At that time the worker writes a short message asking how it went, using what you said as context.
Follow-ups come before todo check-ins but obey every rule above: they wait out quiet hours, snooze,
low-energy mode, the daily limit, and the six-hour spacing. Each is asked at most once, and one
that can't be asked within 48 hours of its time expires unsent. A follow-up must be between 10
minutes and 30 days away, and you can have 20 scheduled at once.

- `/followup` lists scheduled follow-ups, then recently asked, cancelled, or expired ones.
- `/followup cancel <id>` cancels one. In chat, `list_follow_ups` and `cancel_follow_up` do the same.
- `/proactive show` reports how many are scheduled.

Delivered check-ins are not part of any conversation, so the assistant is shown the check-ins it
sent in the last 24 hours (at most three). When you reply "It went really well!", it knows what you
are answering.

## Reminders

In interactive chat, ask “Snooze my dentist reminder until Friday at nine.” The assistant can look
up owned reminders by text, clarify which reminder or time you meant, and propose a fixed local
date/time. Approving runs the same atomic snooze as the command; rejecting leaves the reminder alone.
The replacement retains the original delivery destination. Routines cannot request this tool.

Reminder times use the user's configured IANA timezone. Ambiguous daylight-saving transitions must
be clarified with an explicit UTC offset; nonexistent local times are never shifted automatically.
If a reminder becomes due while awaiting approval, scheduling fails instead of sending it
immediately.

- `/reminder` lists active reminders.
- `/reminder all` includes bounded delivered and cancelled history.
- `/reminder cancel <reminder-id> confirm` directly cancels a pending or retry-waiting reminder.
- `/reminder snooze <reminder-id> <Nh|Nd>` atomically replaces a pending or retry-waiting reminder
  with one due relative to now, up to 30 days later. In-flight delivery is never replayed, and todo
  notifications must instead be changed through their todo due time.
- `/timezone` displays the current timezone.
- `/timezone <IANA-name>` updates the timezone used for future reminders.

Reminders for disabled users remain stored but are paused until the account becomes active again.
Due reminders are atomically queued into an owner-scoped SQLite outbox. Delivery attempts survive
restart, use random claim tokens and a five-minute claim lease, and retry transient failures at most
five times with exponential backoff capped at one hour. Attempt history is retained. Delivery is at
least once: a process failure after a remote transport accepts a reminder but before the local delivery record
is committed can cause a duplicate notification. An interrupted approved write is not retried
automatically; use `/reminder` to verify whether the reminder was created.
Reminder destinations are stored as neutral transport/address pairs and remain bound to the
transport where the creating turn originated.

## Automations

Automations are deterministic recurring notifications, not unrestricted autonomous agent runs.
They run once daily or on selected weekdays at one local wall time, retain the IANA timezone chosen
at creation, and remain bound to the originating owned delivery target. At most 20 non-cancelled
automations may exist per user.

- `/automation create daily <HH:MM> <text>` creates a daily notification.
- `/automation create weekly <mon,wed> <HH:MM> <text>` creates a selected-weekday notification.
- `/automation [active|all]` lists automations.
- `/automation show <automation-id>` shows the schedule, state, and revision.
- `/automation pause <automation-id>` pauses an active or needs-attention automation.
- `/automation resume <automation-id> [earlier|later|skip]` resumes it.
- `/automation cancel <automation-id> confirm` permanently cancels it.

Each run creates an immutable owner-scoped occurrence and a durable outbox entry. Downtime is
coalesced into one late occurrence rather than replaying every missed notification. Ambiguous or
nonexistent DST occurrences put the automation into `needs_attention`; ambiguous times require
`earlier`, `later`, or `skip`, while nonexistent times require `skip`. A terminal delivery failure
pauses the automation. Delivery is at least once under the same claim, retry, and attempt-history
rules as reminders.

## Autonomous routines

Autonomous routines run one bounded, advisory model review on a daily or selected-weekday schedule.
Each run snapshots at most 20 open todos, uses the model alias selected when the routine is created,
and delivers the result through the durable outbox. Tool-capable models may make one tool round
containing at most two calls; the second model request receives those results with no tools, so a run
is capped at two model requests. Read-only tools execute automatically. Each routine has an action
policy: `read_only`, `internal_write` (the conservative default), `external_write`, or `destructive`.
The policy controls which risk classes the model can see. A separate tool scope can limit writes to
todos, reminders, automations, or a comma-separated combination; read-only context tools remain
available. Every allowed write still becomes an immutable proposal and cannot execute until
explicitly approved by the owner. Financial tools, source-bound memory writes, and unclassified
future write tools remain excluded. At most five non-cancelled routines may exist per user, and a
routine never has more than one nonterminal run.

- `/routine create daily <HH:MM> [actions=<policy>] [tools=<scope>] <goal>` creates a daily routine.
- `/routine create weekly <mon,wed> <HH:MM> [actions=<policy>] [tools=<scope>] <goal>` creates a selected-weekday
  routine. The optional policy is `read_only`, `internal_write`, `external_write`, or `destructive`;
  omitting it uses `internal_write`. Scope defaults to `all`.
- `/routine [active|all]` lists routines.
- `/routine show <routine-id>` shows its schedule, model alias, action policy, tool scope, state, and revision.
- `/routine run <routine-id>` queues one immediate bounded run without changing the recurring schedule;
  it is rejected while another run for that routine is nonterminal.
- `/routine runs <routine-id>` lists up to 20 recent status-only runs, including scheduled versus
  manual origin.
- `/routine runs show <run-id>` shows timestamps, retry and failure state, consumed budgets, proposal
  IDs and states, and delivery status without goals, snapshots, output, or raw tool arguments/results.
- `/routine dashboard` shows deterministic health for every non-cancelled routine, recent delivery
  and failure counts, the latest run, its next schedule, and actions awaiting a decision.
- `/routine goal <routine-id> <goal>` changes the goal for future runs.
- `/routine schedule <routine-id> daily <HH:MM>` or `/routine schedule <routine-id> weekly
  <mon,wed> <HH:MM>` changes the future schedule.
- `/routine skill <routine-id> <skill-name|none>` pins a skill revision for future runs (see
  [Skills](#skills)).
- `/routine model <routine-id> <model-alias>` changes the model used by future runs after verifying
  that the alias is currently available.
- `/routine policy <routine-id> <read_only|internal_write|external_write|destructive>` changes which
  action risk classes future runs may propose.
- `/routine scope <routine-id> <all|todos[,reminders,automations]>` changes which write-tool families
  future runs may propose.
- `/routine pause <routine-id>` pauses it and cancels pending work.
- `/routine resume <routine-id> [earlier|later|skip]` resumes it with explicit DST resolution.
- `/routine cancel <routine-id> confirm` permanently cancels it.
- `/routine actions [pending|all]` lists proposed actions and execution states.
- `/routine action show <action-id>` shows the immutable summary, risk, expiry, and attempts.
- `/routine action approve <action-id>` approves one proposal for durable execution.
- `/routine action reject <action-id>` permanently rejects one proposal.

Routines can also be managed in chat. "Which routines do I have?" uses the read-only
`list_routines` and `get_routine` tools, which show each routine's schedule, next run, model,
action limits, pinned skill, and recent runs. "Pause the Friday review" and "Every Friday at 9,
review my overdue todos" become approval cards:

- `change_routine_state` pauses or resumes a routine. The card names the routine and is bound to
  its revision; resuming shows the next run, and a routine that needs attention resumes only with
  an explicit `earlier`, `later`, or `skip` resolution.
- `create_routine` previews the goal, schedule, time zone, next run, model, action limits, skill,
  destination (this conversation), and delivery (every run reports here) before anything is saved.
  The model shown on the card is the one used; if the selected model changes before approval, the
  proposal is rejected. Chat can create `read_only` or `internal_write` routines; broader policies,
  skill pins, and cancelling remain slash commands.

Routines cannot use any of these tools.

The scheduled occurrence, goal, model alias, todo snapshot, action policy, tool scope, and budgets
are immutable for a queued run. Configuration edits affect only future runs. Claim tokens prevent
duplicate completion;
stale claims recover after ten minutes, transient model failures retry at most five times with
bounded backoff, and a terminal generation or delivery failure is not silently replayed. Delivery
remains at least once. Content-free run transition events are retained for 90 days; goals, snapshots,
and generated text are never copied into audit or telemetry records. Portable export and restore
preserve routine definitions but intentionally exclude run, claim, attempt, event, and delivery
history.

Action decisions expire after 24 hours and are owner-scoped across linked transports. Approved
actions use immutable argument hashes and idempotency keys, random execution claims, at most five
rate-limit retries, and content-free 90-day events. A timeout, shutdown during execution, or stale
running claim becomes terminal `outcome_unknown` and is never replayed automatically. Routine or
account cancellation cancels work that has not started; an in-flight action is recorded as unknown.
At most ten undecided routine actions may exist per user. Tool arguments, summaries, and results are
not copied into audit or telemetry records. Terminal action states enqueue one durable, status-only
notification to the destination captured with the proposal. The notification includes only the
state, action ID, and `/routine action show` command; delivery uses the standard bounded outbox
retries and never changes or replays the completed action.

When a routine result is delivered through Telegram, each still-pending action is accompanied by
Approve and Reject buttons. The callback is translated into the same owner-scoped command used by
the terminal and HTTP interfaces; stale, expired, cross-owner, and duplicate button presses remain
inert. At most two action rows are attached, matching the routine tool-call budget, and retries
re-read pending state so already-decided actions do not receive fresh controls.

## Architecture

Transport adapters authenticate principals and map input through the shared command parser and
executor into `ApplicationServices`. The core owns authorization, shared conversation locking,
approvals, models, memories, todos, reminders, automations, autonomous routines, proactivity, and
durable notification delivery. `App` supervises the reminder queue, automation scheduler, autonomous
routine generation, proactive generation, memory extraction, and outbox delivery workers with the
other runtime components. The terminal adapter owns
the local workspace, authenticated reattachment, and durable inbox; Telegram retains onboarding,
bot-target parsing, inline keyboards, document delivery, and provider errors; HTTP owns bearer
authentication and versioned JSON; the standalone CLI owns terminal output and local artifact writes.

The SQLite deployment model is one application process. Per-user delivery locks coordinate active
sends with account disable operations inside that process; multiple application instances are not
supported.

Inbound operation IDs are namespaced by transport and identity. HTTP requires an
`Idempotency-Key` on every execution. Reads may be replayed, conversation turns reuse their durable
turn result, and successful mutations consume the key at most once. Reusing a key for changed input
is rejected. Approval decisions may cross linked transports, but reminder delivery remains bound to
the owned terminal or Telegram destination selected when the originating turn began.

## API Tokens

An active user can manage personal API credentials from any command interface:

- `/token create <label>` creates a token and displays its secret once.
- `/token` lists token metadata without secrets.
- `/token revoke <id> confirm` revokes a token.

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
printable ASCII `Idempotency-Key` of at most 128 characters. The optional delivery transport may be
an owned linked `telegram` or `terminal` identity. When omitted, the API selects Telegram when owned
and otherwise uses terminal; the standalone CLI uses this automatic selection by default.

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

`POST /api/v1/game/reflection-advice` is a bearer-authenticated, tool-free companion endpoint for
the optional game integration. It accepts only a bounded boss identity, floor number, reflection
meters, and the two displayed choice labels. It uses the authenticated user's selected model and
Balanced/Warm/Direct behavior profile, but never loads memories, conversation history, calendar
data, or application tools. The exact response contains one typed choice and one short rationale.

## CLI

Set `ASSISTANT_API_TOKEN` to a token created with `/token create`. `ASSISTANT_API_URL` defaults to
`http://127.0.0.1:3000` and may include a deployment base path.

```powershell
$env:ASSISTANT_API_TOKEN = "amx_v1.<id>.<secret>"
cargo run --bin assistant-cli -- me
cargo run --bin assistant-cli -- commands
cargo run --bin assistant-cli -- exec /timezone
cargo run --bin assistant-cli -- exec --idempotency-key retry-1 "hello"
cargo run --bin assistant-cli -- chat
cargo run --bin assistant-cli -- data-export .\user-data.json
cargo run --bin assistant-cli -- data-restore .\user-data.json --idempotency-key restore-1
cargo run --bin assistant-cli -- account-delete --confirm-delete-my-account
```

`exec` generates a fresh idempotency key unless `--idempotency-key` is supplied for a deliberate
retry. `chat` sends one line per request and exits on EOF or `/quit`. Returned artifacts use a
sanitized server filename by default; `--output <path>` selects a path and `--force` is required to
overwrite an existing file. API responses are capped at 15 MiB. Exit codes distinguish unexpected,
local-input, authentication, conflict, and availability failures.

## User Data Lifecycle

`data-export` downloads a schema-versioned portable archive capped at 10 MiB. It includes user
settings, conversations and rolling summaries, memories and provenance, reminders, follow-ups,
todos and status history, recurring automations, projects with their resource membership, skills,
the companion's self with its revision history, and read-only calendar source configuration. It intentionally excludes identities, API credentials,
idempotency receipts, worker claims, delivery attempts, and observability telemetry.

The archive holds each feature's records under its section name, such as `todos` or
`memories`; each feature's `archive` module defines its section, and `user_data/sections.rs` lists
them in restore order.

`data-restore` validates the complete archive before atomically replacing the authenticated user's
portable state, and reports how many records it restored in each section. It remaps internal IDs and delivery addresses to identities owned by the destination
account. An `Idempotency-Key` makes an exact retry a no-op and rejects reuse with different archive
data. The HTTP equivalents are `GET /api/v1/user-data` and `PUT /api/v1/user-data`.

`account-delete --confirm-delete-my-account` permanently deletes the authenticated account, all
owner-scoped rows, linked identities, and API tokens. The last active administrator cannot delete
their account. The HTTP equivalent is `DELETE /api/v1/account` with
`{"confirmation":"DELETE MY ACCOUNT"}`.

For a consistent operator backup of the entire single-file SQLite database, stop the runtime and
run:

```powershell
cargo run -- --backup-database .\assistant-backup.db
cargo run -- --restore-database .\assistant-backup.db --confirm-restore-database
```

Backup refuses to overwrite a file. Restore checks SQLite integrity and requires an exact current
migration set before atomically replacing the configured `DATABASE_URL`; invalid backups leave the
existing database unchanged.

## Model Selection

Users can manage their model choice with these shared commands:

- `/model` lists enabled administrator-approved aliases and marks the current and default models.
- `/model set <alias>` pins an exact, case-sensitive alias for the user.
- `/model reset` removes the override and follows the administrator default again.

If an explicitly selected model is disabled, the assistant does not silently fall back. The user
must select another available alias or reset their selection.

Administrators can inspect provider details with `/provider` and the detailed model catalog with
`/model catalog`. Provider and model mutation commands remain administrator-only.

To enable a model from its source, open `/model browse` and select a configured provider.
OpenRouter is added alongside your initial provider on startup, including for existing catalogs.
If the public OpenRouter endpoint was bootstrapped as `default`, its source name becomes
`openrouter` unless that name is already taken. The model alias `default` is independent of the source name.
Browsing its public model list needs no key. Run `/setup` to list available setup targets,
or go directly to `/setup openrouter` in the
attached terminal as an administrator. Check the displayed endpoint, then enter the API key in the
masked prompt and press Enter. The runtime saves it in its OS credential store and uses it immediately.
Groq is likewise added on startup as `groq` (`https://api.groq.com/openai/v1`, or `GROQ_API_KEY`)
unless a source already uses that endpoint; `/setup groq` saves its key. Groq and other
OpenAI-compatible sources that report `context_window` and `max_completion_tokens` fill in those limits.
Gemini is added the same way as `gemini` (`https://generativelanguage.googleapis.com/v1beta/openai`,
or `GEMINI_API_KEY`); get a key from Google AI Studio and run `/setup gemini`. Its browse list reads
Google's native model list for context and output limits, so tool and image support must be added
when enabling a model. Free-tier keys may let Google use prompts to improve its products; use a
paid key for private data. Use an API key only: signing in with a Google AI subscription from
third-party tools violates Google's terms.
Use the same command with any other configured source name to set or replace its key.
For an OpenAI-compatible endpoint without authentication, no key is needed. Register new endpoints
with `/provider add <name> openai_compatible <base-url>`, then run setup if needed.

Keys entered in setup are not stored in chat history, `.env`, or SQLite backups. After restoring
on a different machine or runtime OS account, run setup again. Linux requires an accessible Secret
Service; Windows uses Credential Manager and macOS uses Keychain. An existing environment key is used
until a key is saved for that provider. Initial model bootstrap and unrelated application settings
still use the existing configuration.
In the terminal, click **Models** or type `/model` to open the models window. Select a model and
press Enter to switch; Esc closes the window without changing anything. Admins can browse a
provider's catalog from there: enabling a catalog model asks for an optional alias and limits
first. You can also type its exact cached model ID in `/model use`.
The local alias is optional: `/model use openrouter google/gemma-4-31b-it:free` uses the existing
alias or creates `google-gemma-4-31b-it-free`. Supply limits if the catalog doesn't report them.
The same workflow is available as plain commands in Telegram, HTTP, and the CLI:

```text
/model browse openrouter
/model browse openrouter --tools qwen
/model use openrouter <choice> my-model
/model use local <choice> local-chat context=32768 output=4096 caps=text,tools
```

Use `page=2` for more results. OpenRouter supplies suggested capabilities and token limits where
reported. In the terminal, `/model use openrouter ` offers models from that source's last cached
list. Type part of a model ID or display name, select with ↑/↓, then Tab inserts the choice code.
If there is no cache yet, run `/model browse openrouter` first. Autocomplete does not refresh it.
The top provider's output ceiling is a suggestion, not a guarantee for every route.
Compatible sources need only return `{"data":[{"id":"…"}]}` from `GET <configured-base>/models`.
Unreported capabilities default to text-only until an administrator specifies them. Confirm actual
context and output limits when missing. `/model add` still supports manual configuration.
Enabling and selecting commit together and never change the deployment default or another user's selection.

Each configured source has its own persistent one-hour cache. Search and paging reuse it;
`/model browse <source> --refresh` requests a fresh complete list. If the refresh fails, the last
successful list remains available with its timestamp and a warning. Without a cache, fix the source
or credentials and retry. An enabled alias missing from a later complete list is marked in `/model`;
no catalog or chat error deletes it or changes its routing.

## Voice Notes and Photos

On Telegram you can send your companion a voice note or a photo, and it replies as if you had
typed. Each owner chooses which models may receive them; until you choose, both are declined and
nothing is downloaded.

```text
/media
/media vision <alias>
/media voice groq whisper-large-v3-turbo
/media vision off
/media voice off
```

- **Photos** go to an enabled model alias with the vision capability. It describes the photo in a
  few sentences and quotes any text it can read. Your message becomes `[Photo: …]` followed by your
  caption, and your usual chat model answers it. Photos up to 5 MB are accepted.
- **Voice notes** go to a speech model on an OpenAI-compatible source with an
  `/audio/transcriptions` endpoint, such as Groq or OpenAI. The model must support
  `response_format=verbose_json`, as Whisper models do. Your message becomes `[Voice note] …`.
  The reply, and every approval card it asks for, starts with `🎙 Heard: “…”`. Voice notes up to
  five minutes are accepted.
- **Uncertain transcriptions** don't run. Whisper's own measures decide this: likely silence, low
  confidence or repeated text. You see the transcript with **Send it** and **Discard** buttons;
  it waits in memory for ten minutes and is forgotten on restart.

What is kept: the photo and the audio leave your machine only for the model you chose, once each.
They are never stored, logged or exported. The description or transcript is kept, as your message,
so history, search, memory and Retry work as for typed text. The two choices travel in the portable
archive; on restore, a choice the new runtime can't honour is turned off.

## Evaluation Harness

The repository includes a deterministic, provider-independent behavior scorer covering memory
selection, tool calls and approval policy, autonomous routine proposals, proactive decisions, and
response tone. Routine cases verify proposal relevance, refusal of unavailable unsafe actions,
approval gating, and the two-proposal ceiling. Evaluation suites describe prompts, context, expected
behavior, and minimum aggregate or per-dimension scores. Result files contain observations captured
from a candidate model or application run.

Run the checked reference observations against the core suite:

```powershell
cargo run --bin assistant-eval -- --results evals/reference-results.json
```

Use `--suite <path>` for another suite and `--json` for a machine-readable report. A passing run
exits with code 0, a threshold regression exits with code 1, and invalid input exits with code 2.
Tool argument expectations use recursive JSON object subsets, so a suite can assert safety-critical
arguments without coupling itself to every optional field emitted by a model.

## Development

The isolated `game` workspace crate contains a deterministic endless-extraction roguelite about
Jeremy, an adult man trapped in a psychological dungeon built from hobbies he has turned into
substitutes for human connection. Defeating a hobby offers a choice between reaching out to another
person (extracting) or finding another distraction (descending). The grotesque comedy sits over a
sincere rule: hobbies are not the enemy; Jeremy's obsessive avoidance is.

```powershell
cargo run -p assistant-game
```

Use WASD to move, the mouse to aim and fire, and Space to dash. F2 toggles the character-art lab.
Arrow keys tune movement speed and
dash distance at runtime; Page Up and Page Down tune projectile speed. F3 toggles the enemy-intent
debug overlay. F4 opens a repeatable non-canonical dialogue fixture, F5 plays its one-shot bark, and
F6 toggles the current interactive item-hover lab. F7 mutes audio, while F8 and F9 lower and raise the
master volume. F10 toggles the developer tuning dashboard; normal play uses a compact HUD instead.
Conversations use Up/Down, Enter, and Escape.
New runs begin with a deterministic phone-chat cutscene that waits at every beat: Enter or Space
advances, and Escape skips directly to gameplay. The cutscene is presentation-only and is not
replayed when continuing an existing checkpoint. Cutscenes share one bounded director and visual
rig; scripts declare timed append/replace text, backdrop and accessibility-safe flash colors,
optional prop animation, and a typed completion outcome rather than implementing bespoke update
systems. F11 on the title screen cycles through clearly marked, non-canonical previews of every
registered cutscene and always returns to the title without touching run or save state.
F12 on the title screen enters a non-canonical deterministic combat lab covering a Lunger pack,
ranged pressure, the Dink Tank, and the Goon King. F12 advances to a fresh encounter and Escape
restores the exact in-memory run, equipment, player, and pending checkpoint state without persisting
lab outcomes.
The title, extraction, and terminal menus use Up/Down and Enter. Escape pauses an active run; T from
the pause screen returns to the title and discards progress after the latest safe room checkpoint.
The LLM companion is disabled by default and can be enabled in Settings. Launching the game with F9
from the attached assistant UI automatically supplies a short-lived, reflection-only credential,
refreshes it while the child process runs, and revokes it when the game closes. Standalone
`cargo run -p assistant-game` launches may instead provide `ASSISTANT_API_TOKEN` and, optionally,
`ASSISTANT_API_URL`. On a boss reflection screen, G requests guidance without changing the selection
and C delegates that one choice. Delegated output must validate to a typed Lie or Admission before it
can enter the existing atomic transition; failures and stale responses leave both manual choices
available. Credentials never enter settings or run saves, HTTP is restricted to loopback, remote
endpoints require HTTPS, and redirects are refused.
Title and pause menus expose persistent settings for master, effects, and music volume plus screen
shake, hit-stop, damage flashes, and telegraph intensity. Settings use their own exact-schema,
checksummed two-slot journal, so a torn write falls back without touching run checkpoints.
The current values remain visible in the sandbox. A non-canonical test enemy uses a
fixed-rate behavior controller and obstacle-aware A* navigation, then cycles through chase, visible
attack telegraph, committed lunge, and punishable recovery states. Its behavior, pathfinding, and Bevy
execution are separate layers so future enemies can share navigation without sharing its personality.
Multi-enemy rooms use deterministic encounter rosters stored in the renderer-independent room model.
The cyan ranged coward seeks a clear firing lane, retreats when rushed, commits to telegraphed shots,
and responds to the cursed avoidance effect without sharing the lunger's controller. Shared separation
keeps enemies from stacking, rooms clear only after the complete roster is defeated, and player death
ends the run. Retry recreates the complete run from its displayed root seed.
Combat layouts now shape their rosters: twin pillars host flanking Lunger packs, center cover and
split lanes favor one ranged defender backed by Lungers, and open rooms mix pressure without cover.
Rosters stay within the floor's threat budget, four enemies, and one ranged enemy; four distinct
authored spawn positions avoid stacking additional enemies onto the first slot.
Lunges and Dink Tank charges stopped by cover or walls stagger the attacker. Strong knockback slams
do the same. A slam creates a 0.9-second double-damage window and interrupts the enemy into recovery;
ordinary pursuit does not trigger it, and impacts cannot refresh an active stagger. Stone fragments,
a brief impact pulse, sound, and accessibility-scaled hit-stop communicate the opening.
Confirmed combat outcomes feed a presentation-only effects queue: hits produce directional chunky
fragments and a bounded 35 ms combat freeze, deaths produce deterministic radial bursts, and room
completion adds a brief stamp plus door emphasis. Feedback entities are capped and cleared across
resets and room transitions. Used Tampon infection and Spiked Drink sleep each have distinct cosmetic
bursts without giving presentation code authority over item or combat state.
The same authoritative outcomes feed a separate typed audio queue. Procedurally generated placeholder
sounds distinguish shots, impacts, damage, enemy archetype telegraphs, boss transitions, room clears,
descent, extraction, and defeat. Menu, exploration, combat, and boss ambience switch independently of
simulation state. Deterministic pitch variation, per-class cooldowns, sixteen total effect voices,
and cue priorities keep rapid fire bounded while protecting warnings and terminal payoffs. Audio can
observe outcomes but cannot mutate combat, run, item, or save state.
Enemy controllers also publish typed attack previews. Reused chunky bands show committed lunge,
single-shot, boss-charge, and three-ray spread geometry, clip against cover and room bounds, then fade
into short red attack trails. Broken violet recovery markers expose punish windows, while the boss's
half-health crossing produces a one-shot heavy burst through the same bounded feedback system.
The gameplay HUD shows bounded health blocks, floor, difficulty tier, score, seed, equipped cursed
item state, nearby reward controls, a dedicated boss-health bar, and role icons for discovered reward,
respite, and boss rooms. Short dark fades mark room, floor, menu, extraction, and defeat transitions
without changing simulation timing.
Floor one's farthest room contains the Dink Tank, a possessed solo pickleball machine Jeremy bought
to practice before attending open play. It attacks with committed wheeled charges and three-ball
volleys because Jeremy has somehow converted an inherently social hobby into solitary preparation.
Four seed-stable Floor 1 landmarks carry that premise through the rooms: an abandoned open-play
signup sheet, an unused second paddle, an excessive solo trainer, and a laminated isolation-as-
discipline poster. Each is assembled from at most eight clusters on a fixed 24×24 pixel canvas and
can trigger one short, non-modal Jeremy observation. Observations are idempotent, checkpointed as a
bounded bitset, and have no route back into combat state. Later boss entrances may acknowledge which
reflection meter leads, changing only their presentation text.
Floors three and beyond currently culminate in the Goon King, a tissue-crowned flesh blob fused to a filthy
office chair. Unlike the Dink Tank's committed charges and three-ball volleys, the Goon King parks
the chair and fires bounded rotating rings of tissue projectiles around a clearly telegraphed safe
wedge. Below half health, the blanket comes off, the wedge reverses direction, and the spiral gains
faster additional pulses. Authored poses observe this combat intent without changing it. Approved
bosses deliver short combat barks from
a bounded presentation-only queue. The text remains upright, pixel-snapped, anchored above its boss,
clamped to the readable playfield, and subject to replacement cooldowns; attack intent and confirmed
phase changes may request a bark but the bark system cannot alter combat state. Defeating a boss
freezes combat and opens a typed reflection choice. Each boss offers Jeremy a hobby-shaped lie and a
direct admission of the
need beneath it. The lie fills a bounded Avoidance meter; the admission fills a bounded Vulnerability
meter. The run model applies this transition atomically and checkpoints the safe boundary instead of
letting dialogue presentation mutate arbitrary game state. The extraction decision follows: cash out
into a run summary or descend while retaining cursed-item state and recovering two health. Extraction
resolves one of three typed, deterministic epilogues from the meter comparison: a direct admission, a
hobby-shaped invitation, or a one-word unfinished draft. Every route sends an actual reply and shows
the resulting manually advanced phone exchange before returning to the outgoing message, short
epilogue, complete run statistics, and final `PERSONAL GROWTH™` totals. The cutscene begins only after
the extraction and terminal save transition succeed; it cannot change score or combat state. Death
is terminal;
room clears, kills, damage, elapsed time, deepest floor, seed, and non-farmable score accumulate until
extraction or defeat.
Items use typed definitions and stateful instances stored by either a persistent room reward or the
single cursed-passive equipment slot.

### Floor-one wellness facility, gratitude, and support enemies

Floor one is dressed as a single-occupancy wellness/recreation facility: sage courts, cream signage,
institutional-purple equipment, empty perimeter seating facing metrics, a private doubles arena,
and role-specific reward/respite spaces. Solid prop faces stay within the existing collision
footprints. Decorative seating lives outside the walkable room; floor paint has no collision.
**F10 from the title** jumps to eight non-canonical environment previews. **F12** cycles onward;
Escape restores the original run. The first-floor art uses small, integer-aligned clusters and a
shared restrained palette, rather than randomized visual noise.

Selected ordinary encounters contain one **Compulsory Gratitude Circle**. It starts dormant for a
seeded 4–6 seconds, warns for 1.25 seconds with a filling segmented border, then slows walking and
enemy travel by 35% for two seconds. Dashes, projectiles, and attack timers are unaffected. The cycle
uses fixed simulation ticks, pauses with gameplay/hit-stop, and becomes harmless immediately on room
clear. Circles avoid obstacles, door approaches, pods, respite rooms, and boss arenas; a route around
each is always available. Restarting an encounter starts its same seeded cycle dormant.

The **Affirmation Dispenser** is a six-health support kiosk with bounded health scaling. Its tongue
extends toward one ordinary client within 240 units and clear line of sight. A 0.9-second windup
grants one visible gold-star shield. The shield absorbs one projectile hit while preserving knockback
and consuming a piercing shot's normal hit budget. Breaking it triggers a three-second support
cooldown; a wall slam strips protection and grants the normal vulnerability window. Losing range or
sight requires a fresh windup. Dispenser death removes its protection, and it cannot protect itself,
another Dispenser, a boss, or an Accountability Partner. It neither attacks nor retreats when alone.

Seeded generation orders ordinary rooms by distance from the start and introduces circle-only,
support-only, then combined families alongside baseline encounters. These replace existing pressure
within the normal threat budget. No room stacks Dispensers or combines one with ranged enemies in
this version. F12 adds **Compulsory Gratitude**, **Supported Avoidance**, and **Advanced Gratitude**
combat previews before the environment previews. These mechanics grant no extra currencies for
shield breaks, reconnects, or hazard cycles.

### Floor two — volunteer logistics

Floor two is now a distinct, playable volunteer-coordination chapter. Its premise is compulsive
usefulness: Jeremy does worthwhile work while treating an endlessly renewed workload as a reason
to postpone companionship. Recipients are not enemies or caricatures. Enemy role names, the boss
identity, signage, and the labeled working reflection are provisional authoring material.

The deterministic ten-room layout has an ordered main route: arrival, cart introduction,
coordinator introduction, sorting belts, cart/belt combination, dispatch, combined logistics,
respite, and boss. A guarded donation-storage branch offers an existing item. The seed mirrors
the route and selects the branch side; encounter progression remains ordered. Floor one retains
the Dink Tank and Connection Center; floor three onward retains the Goon King.

- **Supply cart:** a long, cardinal-direction delivery charge. Its direction locks during a
  1.2-second warning; a 0.6-second committed run is followed by recovery. It now approaches at
  190 units/second, opens after 0.55 seconds when within its 420-unit engagement range, and has
  ten base health so the introduction can show a delivery run before it is defeated. Wall slams use the existing
  interruption and double-damage window.
- **Coordinator:** marks Jeremy's current location, then activates a bounded dispatch zone.
  Move out, dash through, or shoot the coordinator during its warning to cancel the assignment.
  Killing or interrupting the owner removes its pending zones. Normal invulnerability, protection,
  damage statistics, and death handling apply.
- **Sorting conveyors:** two opposing transport lanes with a six-second cycle: idle, one-second
  warning, 2.5 seconds transporting, then recovery. They move both Jeremy and enemies through the
  existing collision resolver. Dashes ignore their displacement; the center and perimeter remain
  outside the belts. Clearing the room parks them. They deal no direct damage.
- **Coordination boss [identity TBD]:** alternates marked assignments, a committed delivery run,
  and a three-projectile dispatch volley. Below half health it reverses the attack ordering and
  marks two separated zones per assignment. It uses the standard boss completion/reflection path.

Presentation uses slate-blue rooms, cardboard supply stations, taped storage obstacles, opposing
conveyor arrows, and distinct limited-palette 2× pixel-cluster enemy rigs. The boss is a provisional
mobile assignment desk. Warnings remain spatially visible without audio; combat uses the shared
telegraph/impact sounds and existing accessibility settings. Room art is cached between stage and
belt-state changes rather than rebuilt every frame.

Every volunteer enemy defeat requests a checkpoint. Saved rooms retain their role and defeated
slots. Restart rebuilds surviving enemies and begins machinery from a safe idle state. Reflection
changes only through the explicit boss-reflection choice; volunteering, route selection, and combat
do not independently change the meters. All generated encounters stay within the existing limits.
The optional companion accepts only the exact allowlisted volunteer reflection on floor two;
its isolated context and tool restrictions are unchanged.

```powershell
# Complete chapter, starting in arrival; walk through the visible door.
cargo run -p assistant-game -- --volunteer-preview

# Isolated mechanics and boss starts.
cargo run -p assistant-game -- --volunteer-preview=combined
cargo run -p assistant-game -- --volunteer-preview=boss
cargo run -p assistant-game -- --volunteer-preview=phase2
cargo run -p assistant-game -- --volunteer-preview=reflection
```

Other fixtures: `cart`, `coordinator`, `belts`, `cart-belts`, `dispatch`, `respite`, `donations`,
`charge`, `volley`, and `handoff`. Charge/volley fixtures begin the live boss cycle with that attack.
**R** restarts, **P** pauses, **F12** advances fixtures, and **Escape** restores the original run,
equipment, player state, and conveyor clock. In the volunteer reflection preview, **1/2** choose
the working response; the preview stops at the extraction/descent handoff. Preview rewards cannot
persist. The ordinary run retains its existing reflection and extraction controls.

#### The facility's workload performance

The upper wall connects **intake → meal packing → dispatch**. Three bounded parcels travel the
service line, changing from cardboard supplies to shallow meal trays and sealed packages. A press
seals trays; supplies remain visibly ready for collection. The three-slot assignment board marks
a task complete, removes its row, and unfolds replacement work: **ONE MORE THING**. This eight-second
presentation cycle is independent of combat and adds no collision, rewards, or reflection changes.

The respite room instead has a warm seating area, two chairs, two cups, and no assignment board.
Helping produced something useful; the institution's endlessly renewed demands are the contradiction.

After an observed completed boss attack, the desk performs a 1.3-second ceremony: the stamp falls,
**COMPLETE** appears, and three paper sections unfold into **ONE MORE THING**. The existing combat
recovery window remains authoritative. Wall-slam interruptions cancel the ceremony; loading into
recovery does not invent a completion event. Two quiet mechanical cues accompany the stamp and paper
release. The boss's identity remains provisional.

Factory and desk clocks pause with gameplay, dialogue, and hit-stop and are included in lab snapshots.
Reduced effects use fixed parcel stations and discrete stamp/paper poses. All transient presentation
is bounded, and the presentation systems observe rather than modify combat. No save-schema change.

Held-pose review, isolated to matching non-canonical fixtures:

```powershell
cargo run -p assistant-game -- --volunteer-beat=packing
cargo run -p assistant-game -- --volunteer-beat=stamp --volunteer-play
cargo run -p assistant-game -- --volunteer-beat=unfold --volunteer-low-motion
cargo run -p assistant-game -- --volunteer-beat=break
```

Other beats: `intake`, `dispatch`, `board`, and `stacked`. **N** steps presentation 0.2 seconds,
**P** pauses, **R** resets, and **Escape** restores the original run. Held poses suspend gameplay
simulation; `--volunteer-play` advances only the sampled presentation, capped at eight seconds.

#### Live route rehearsal

```powershell
cargo run -p assistant-game -- --volunteer-review --volunteer-review-exit
```

This opt-in lab driver sends normal movement, aiming, firing, dodge, and reflection-choice inputs
through the actual game systems. It does not set health, kill enemies, teleport, grant items, or
clear rooms. It includes the donation detour and respite, logs room-clear time and damage locally,
and stops at the extraction handoff, defeat, or a bounded timeout. The exit flag closes the window
afterward. Inputs are released on preview exit; **R** restarts the rehearsal. The driver is inactive
outside its full-route lab fixture and cannot persist rewards.

The October 25 controlled rehearsal exposed carts committing beyond their reach and dying before
their first run. After the range/opening/speed/health adjustment, the same driver completed the route
in **86.5 seconds**, including the detour, with two hits taken and one health recovered at respite.
Cart introduction: **3.1 seconds**; combined logistics: **7.0 seconds**; boss: **19.5 seconds**.
These are automated baseline measurements, not predicted first-time-player pacing. Full human
play-feel review remains distinct from this reproducible route check.

### Connection Center — the Preparation Circuit

Floor one's flow is now **Dink Tank → boss reflection → Connection Center → extraction/descent**.
Walk toward the empty chair; the facility warns before closing the direct passage. Clear a Lunger
with an **automatic Personal Space Trainer**, then choose **CONTINUE** or **PREPARE FURTHER** with
**F** near the corresponding panel. Both routes converge on a Lunger + Affirmation Dispenser
encounter. Clearing it opens the readiness area. The waiting figure's identity and meeting dialogue
remain explicit placeholders; later floors retain their existing flow.

The automatic Trainer has a countdown panel instead of an interaction button. Its fixed cycle is
three seconds dormant, one second warning, one leftward shove, and four seconds recovery. It uses
the manual Trainer's knockback and wall-slam rules, affects enemies too, and respects active dashes.
Its marked lane clips at cover and its timing pauses with gameplay/hit-stop. It parks after clear
and starts dormant after restart.

**PREPARE FURTHER** commits to an optional two-Lunger detour away from the chairs. Its advertised
reward is one **protective charge**, awarded atomically with its one-time clear receipt. The charge
occupies no item slot, does not stack, survives descent, and absorbs the next otherwise-valid
damaging hit. Absorption prevents health loss and damage-stat increments, adds no knockback, and
grants the normal 0.75-second post-hit invulnerability window. Dashes, invulnerable contacts, and
Trainer shoves do not consume it. Consumption requests a checkpoint immediately; the health HUD
shows `[+] PROTECTION: 1 HIT` while it remains available. New runs reset protection.

The direct choice permanently declines the detour for this circuit. There is no hidden relationship
timer or meter penalty. At the readiness gate, **F** near the assessment panel reveals three finite,
contradictory requirements. The visibly ordinary side door needs no inspection or approval:
**F: GO ANYWAY** opens it, parks the circuit, and fades out its ambience. Reach the empty chair and
press **F** to sit for the placeholder meeting before the existing extraction/descent choice.

Stable stages are authoritative and checkpointed. Closing partitions wait while any actor overlaps
their new solid footprint; collision and navigation use the same committed obstacle layout. The
player is never crushed or relocated by a partition change. If Jeremy beats the reception warning,
the passage stays open until he returns to the encounter side. Restart recovery reconstructs the
last stable stage at its safe entry and spawns only surviving encounter slots. Interlude enemies
have their own saved roster, separate from the defeated boss room. Every Center kill is checkpointed;
room clears and transitions remove hostile projectiles. Death uses the normal terminal-run journal.
Stage clears grant no additional currencies, score, or reflection changes; actual combat hits,
damage, and enemy defeats are recorded normally.

Launch the full isolated circuit with `cargo run -p assistant-game -- --connection-preview`.
Use `--connection-preview=target`, `=trainer`, `=route`, `=detour`, `=protection`, `=support`, or
`=gate` for individual fixtures. F12 includes all eight after the Observation Court previews.
**R** restarts the current fixture; **F12** advances; Escape restores the original run, player,
equipment, protective charge, circuit progress, and presentation state. Lab checkpoints and rewards
cannot persist. The stationary automatic-Trainer target allows repeated shove/wall-slam inspection.

### Connection Center — presentation staging

The Center now has a stage-driven presentation director: warm stepped light around the waiting
chairs, reception lighting that yields to preparation, partition-edge warnings, floor arrows,
recessed machinery, and an assessment console. Partition indicators remain pending while a closure
is blocked; local motor settling starts only after the authoritative transition commits.

The automatic Trainer's countdown housing, retracting pistons, filling directional lane, warning
tone, and shove sound distinguish it from the manual Trainer. Its sprites are retained and updated
in place. The shared Dispenser visuals use a thin connecting link, a shield marker, a short local
break effect/sound, and a visible recalibration state.

Optional protection receives an oversized certificate frame and a brief eight-cluster acquisition
effect around Jeremy. Readiness inspection runs a local scan and fills its three finite indicators.
**GO ANYWAY** extinguishes assessment activity, dims preparation, removes the Trainer's lane lights,
and shifts focus to the chairs while the quiet facility ambience fades. Player control continues
throughout. The figure and conversation remain identity/narrative placeholders.

All presentation clocks pause with gameplay, modal dialogue, and hit-stop. Turning flashes off
uses steady warning indicators, static acquisition clusters, and reduced machinery motion. Stable
stage recovery adopts the current pose without replaying ceremonies. These effects do not change
collision, encounter timing, equipment, rewards, reflection, or progression; no new save schema is
needed. The lab's existing runtime snapshot includes the presentation clocks.

Two additional F12 fixtures expose **Protection Ceremony** and **Quiet Approach** directly:
`--connection-preview=reward` and `--connection-preview=approach`. **N** replays their presentation
only; **R** reloads the fixture, and Escape restores the original run. Other fixtures retain their
existing controls. Center audio voices and pending Center cues are cleared when switching fixtures.

### Connection Center — coordinated facility spectacle

The equipment now forms one visible institution. A segmented purple service trunk runs along the
service-window sill, with separate Trainer, optional-treatment, support, and certification branches.
Activation travels through the network; the declined detour stays dormant. Wider machinery backing
is drawn behind actors, while foreground certification parts remain within the existing solid gate.

The Trainer has a padded opening casing and tissue-like drive bellows synchronized to its unchanged
3/1/4-second cycle. The protection apparatus occupies a lower-left service alcove: four applicators,
staggered bellows, and a receipt slot perform a 2.2-second treatment ceremony after the authoritative
reward. Immediate charge consumption cancels acquisition effects and the ceremony's receipt cue.
The shared Dispenser has moving aperture shutters, contracting bellows, and a shielding indicator.

The readiness gate assembles a large nested-bracket certification seal over 1.8 seconds. The three
finite inspections produce a scan, partial mechanical alignment, and a stamp/receipt response.
Going anyway interrupts the current alignment and starts a 2.8-second room-wide shutdown: the gate
releases, activity drains backward through the conduits, support and treatment fittings settle,
and the Trainer casing closes. Three ambient machinery layers fade separately. Reaching the chair
early immediately settles the visual sequence; no animation delays movement or progression.

The normal full circuit remains `cargo run -p assistant-game -- --connection-preview`. For rendered
review without manually reaching an animation frame, launch an explicitly non-canonical held pose:

```powershell
cargo run -p assistant-game -- --center-beat=inspection3
cargo run -p assistant-game -- --center-beat=treatment
cargo run -p assistant-game -- --center-beat=shutdown --center-play
cargo run -p assistant-game -- --center-beat=warning --center-low-motion
```

Available beats: `reception`, `clearance`, `ready`, `warning`, `pulse`, `recovery`, `direct`, `detour`,
`treatment`, `consumed`, `assembly`, `inspection1`, `inspection2`, `inspection3`, `interrupted`,
`shutdown`, and `settled`. Each chooses its corresponding lab fixture. **N** advances the sampled
pose by 0.2 seconds; **P** toggles playback; **R** resets the fixture. `--center-play` starts playback
automatically and `--center-low-motion` selects reduced presentation for those poses. Pose sampling
does not drive combat or grant rewards; direct/detour fixtures still contain their normal combat.
Use the existing `--connection-preview=support` fixture for live Dispenser connection/interruption.
The pose override is inactive outside its matching lab fixture. Escape restores the original run.

### Connection Center — the preparation floor beyond the glass

A broad, framed service window now spans the upper wall. Its frosted panes conceal a shallow
perspective view into a much larger preparation floor: three receding rows of paired empty chairs,
individual preparation stations, service lanes, and anatomical drive structures. The near waiting
figure and empty chair remain below the window in their own warmer light. Signage and presentation
equipment have been recomposed around the vista; authoritative geometry and interactions are unchanged.

Entering preparation sections briefly hints at infrastructure behind one pane. Only the committed
**Readiness → Approach** transition begins the 3.6-second reveal, overlapping the existing equipment
shutdown. Broad panes clear from the gate outward, successive depth layers become legible, and one
quiet distant mechanism establishes scale. The window stays clear afterward. Reaching the chair
early settles the reveal immediately; restarting in Approach or Complete adopts the exposed view
without replaying sounds or ceremonies. This derives from existing stages and needs no save-schema change.

Three small empty-station routines remain in the aftermath: a stamp services an empty station,
an applicator shifts an unoccupied chair, and a privacy screen closes around nobody. At most one
routine moves at a time, with quiet gaps; they do not continuously emit audio. Turning flashes off
uses three steady frosting states and freezes the distant routines. Pause, modal dialogue, and
hit-stop suspend all vista clocks. The lab snapshot includes reveal and routine state.

Rendering uses **three cached 256×32 RGBA textures**, a nine-entry palette, and 4× nearest-neighbor
scaling (96 KiB of raw texture data). The persistent vista rig stays below 36 entities. No stations
participate in physics, navigation, combat, or progression, and no textures are rebuilt during play.

Additional held-pose previews use the existing **N** step, **P** play/pause, and **R** reset controls:

```powershell
cargo run -p assistant-game -- --center-beat=vista-concealed
cargo run -p assistant-game -- --center-beat=vista-start --center-play
cargo run -p assistant-game -- --center-beat=vista-full
cargo run -p assistant-game -- --center-beat=vista-reduced
```

Other vista beats are `vista-hint`, `vista-partial`, and `vista-aftermath`. `vista-reduced` also selects
low-motion presentation for the surrounding machinery without changing saved accessibility settings.
These previews are explicitly non-canonical; Escape restores the original run. The waiting person's
identity, relationship, and meeting conversation remain unassigned.

### Connection Center — placeholder meeting

The chair now starts a saved **Meeting** stage. Jeremy aligns with the seat over 0.6 seconds,
then uses a provisional seated pixel-cluster pose. The scene is framed as a psychological
representation; the other person's identity and every spoken line remain explicitly unauthored.
The existing manual cutscene director supplies three authoring slots and an untimed final seated hold.
**Enter** advances; **Backspace** skips directly to the same extraction/descent decision.
**Escape** pauses in a normal run. The game remains playable with these authoring placeholders.

Sitting immediately settles the facility reveal. Movement, attacks, item simulation, and the floor
timer suspend during the meeting. Completion changes only the stage and run phase: both routes,
any inspection count, equipment, and protective-charge ownership lead to the same meeting. Skipping
and completion are idempotent. Restart during the meeting resumes at its opening seated beat;
restart after completion returns to extraction/descent. Reduced effects use a direct seated pose.

Non-canonical previews:

```powershell
cargo run -p assistant-game -- --meeting-preview=approach
cargo run -p assistant-game -- --meeting-preview=sitting
cargo run -p assistant-game -- --meeting-preview=conversation
cargo run -p assistant-game -- --meeting-preview=hold
cargo run -p assistant-game -- --meeting-preview=handoff
cargo run -p assistant-game -- --meeting-preview=reduced
```

The sitting preview holds a midpoint until Enter. Conversation and hold previews use the normal
manual controls; continuing the hold or skipping displays the extraction handoff. In the meeting
fixture, **P** pauses/resumes, **R** resets, and **Escape** restores the original run and presentation
snapshot. Lab completion cannot persist rewards. Equipment stays represented in the existing HUD.

### Observation Court — Please Remain Visible

Floor one may contain one seeded **Observation Court**, an open room with a simple Lunger
encounter, a frosted observation window, and four empty perimeter seats. Two seconds after
entry, its fluorescents switch off in sequence. Emergency lighting reveals vein-like upholstery
and a dotted observation diagram pointing toward Jeremy's sampled position. The seats turn
toward that position one by one; a huge indistinct silhouette passes behind the glass.

The announcement reads **YOUR PRIVACY IS IMPORTANT TO US. PLEASE REMAIN VISIBLE.** The lights
and ordinary court markings return after the eleven-second reveal. The seats remain turned,
and the announcement stays readable after combat. Clearing the encounter lets the active reveal
finish; leaving removes its scenery, and revisiting a cleared court shows a stable final tableau.
Restarting an uncleared encounter restarts the reveal. The room excludes other hazards, Trainers,
Dispensers, pods, and bosses, and its encounter stays within existing budgets.

Lighting masks stay below actors, projectiles, and attack telegraphs. The presentation only reads
game state and pauses with gameplay, modal dialogue, and hit-stop. The **flashes off** accessibility
setting provides gentler dimming and immediate seat-pose changes. Environmental sounds have low
priority and a two-voice cap so combat cues retain priority; no voice recording is required.

From **F10**, cycle with **F12** through the eight existing environment previews to **Observation
Court · Scene**, then **Observation Court · Combat**. **R** restarts either fixture, **N** advances
to the next major beat and holds it, and **P** toggles presentation playback. In the combat fixture,
these playback controls affect only the reveal, so enemies keep fighting. Escape restores the
original run and presentation state. The first preview plays the entire scene without enemies.
Launch that isolated preview directly with `cargo run -p assistant-game -- --observation-preview`.

### Personal Space Trainer

Selected ordinary solo-trainer rooms now contain a **Personal Space Trainer**, a purple machine
with padded flesh-colored arms and the instruction **MAKE ROOM FOR YOURSELF.** Stand near its
floor control panel and press **F**. A one-second warning fills the directional lane markings,
then a single pulse shoves occupants toward the room wall. The machine recovers for four seconds
before it can be activated again, and parks after room clear.

The shove causes no direct damage. It interrupts ordinary enemy attacks and uses existing
knockback and wall-slam rules: a shield survives the shove itself, but a wall slam strips it and
opens the normal 0.9-second vulnerability window. Shoving the Dispenser interrupts its support
link and starts its support cooldown. Jeremy can be pushed too; an active dash avoids the pulse.
Bosses, Accountability Partners, projectiles, and pickups are unaffected. The marked lane uses
occupant centers and clips at intervening cover; the control panel lies outside it.

Placement is seeded between two mirrored positions on the CenterBlock apparatus. There is at
most one Trainer per floor, with a single Lunger encounter, no gratitude circle, and no pod.
Activations cost nothing and award nothing. Fixed simulation timing pauses with gameplay and
hit-stop; restarting an encounter resets the machine to ready. Its art never advances simulation.

**F12** adds three Personal Space previews after Advanced Gratitude: a stationary target, a live
Lunger, and a Lunger with a Dispenser. **R** resets any of these fixtures, **F** operates the panel,
and Escape restores the original run and Trainer state. The supported setup remains lab-only
pending interactive readability/feel review.

### Fulfillment, accountability, and permanent progression

Guarded reward rooms now contain **Fulfillment Pods**. Clear the room to inspect the advertised
offer, then approach and press **F** to spend one **Validation Token**. Offers avoid the equipped
item; a genuine pod can instead advertise two health when at least two health are missing. Spending
and opening happen together, and a purchased item uses the existing E/swap controls. Loose dropped
items must be collected before opening a pod. Tokens carry between floors, start at zero, and cap
at three (four with the permanent wallet upgrade). Each generated floor assigns one combat-room
token award, plus a seeded 25% optional extra. Larger floors can contain a second genuine pod.

Floor one's pod is genuine. Later floors have a seeded 15% chance for the primary pod to be an
**Accountability Partner**, with at most one per floor. Its breathing upholstery and periodically
visible coercive fine print are tells. Shooting or attempting to open it reveals it without spending
a token. It unfolds for one invulnerable second, then pursues Jeremy with a telegraphed short embrace
and a longer sweeping-arm attack. Arms stop at cover; embraces and strong shoves can cause wall slams.
It has 18 base health plus bounded floor scaling, does not summon adds, and drops its advertised item
for free. Killing it does not award the room's tokens, score, or progression credits again.

**F6 on the title screen** opens the permanent-upgrade catalog. Number keys **1–7** purchase finite
upgrades; **Tab** cycles owned starting-item licenses and no item. The catalog offers +1 starting
health, +1 token capacity, +5% movement speed, +1 respite healing, and a starting license for each
existing cursed item. Existing reward-pool items remain available without a license. Upgrades are
snapshotted into new runs; buying an upgrade does not alter a suspended run.

Ordinary room clears secure one catalog credit; bosses secure five. Extraction adds three per
completed floor, capped at fifteen bonus credits. Total earnings cap at 100 per run. Death retains
secured credits, but grants no extraction bonus. Credits, purchases, starter selection, and the run's
banking receipt share the checksummed two-slot save journal, so a rollback restores both sides of a
transaction. Volunteer chapter room roles use save schema 9; development saves from prior schemas are not migrated.
Validation Tokens, current equipment, and reflection meters reset for a new run.

F12 Combat Lab now appends genuine pod, Accountability Partner, empty-wallet, full-wallet, and
recovery-offer previews after its four combat encounters. **T** still cycles items. Lab previews
snapshot/restore the run and player and cannot write permanent credits or saves.

### Cursed items

Items occupy the
single cursed-passive equipment slot. E takes or replaces a nearby item, Q dismisses the offer while
leaving it in the room, I inspects equipped and offered items, and X drops the equipped instance. The
items also change projectile tactics: Used Tampon grants 3.5× shot knockback for wall-slam setups;
Spiked Drink shots ricochet once off cover or room walls; and Found in Mom's Drawer shots pierce one
additional enemy at full vibration. Piercing cannot hit the same enemy twice, ricochets retain the
original lifetime, and projectile effects are captured when fired. In the isolated F12 Combat Lab,
**T** cycles no item → Used Tampon → Spiked Drink → Found in Mom's Drawer; Escape restores the original
equipment along with the run snapshot. The
first approved cursed passive, `Used Tampon`, creates an enemy-avoidance aura and accumulating, visible
room-transition risk for an intentionally unnamed fictional infection; the instance preserves its
state across swaps and floors. Infection reduces maximum health and can transfer a slowing infection
to enemies on contact. Guarded reward rooms can offer the second approved passive, `Spiked Drink`:
it increases fire rate and projectile speed, adds compensable aim sway while firing, and has a
deterministic 10% chance to put the player to sleep on a new room's first visit. Sleeping
blocks input for 1.25 seconds while enemies reposition, but new enemy attack telegraphs remain gated
until wake-up is imminent. The third approved passive, `Found in Mom's Drawer`, is a residue-crusted
"personal massager" whose capped vibration rises with fired shots. Higher settings grant up to 50%
more fire rate while adding proportionally stronger aim sway; vibration cools through fixed,
deterministic ticks after firing stops. Reward generation cycles all three items without duplicating
the currently equipped kind.
Combat systems consume a derived item-effects snapshot rather than checking specific item identities. When
`assistant-game` is built beside
`assistant-maxxing`, F9 in the terminal UI suspends the terminal, runs the game, keeps the local
attachment alive, and restores the terminal when the game closes.
`ASSISTANT_MAXXING_GAME_EXECUTABLE` can point to another absolute development build without changing
launcher behavior.

World-item rendering uses genuinely pixel-authored 24×32 sprite layers, nearest-neighbor 2× display,
small shared palettes, per-kind visual profiles, and a deterministic per-instance motion phase. Used
Tampon keeps separate cotton, stain, mold, and string layers; Spiked Drink keeps glass, liquid, and
foreground layers; Found in Mom's Drawer keeps body, residue, and detail layers. Every layer remains
locked to the same pixel canvas while cursor proximity drives
Balatro-like whole-item tilt, lift, and squash. Shared `Material2d` overlays are deliberately limited
to stepped glints, palette tint, and coarse dithering instead of simulated glass optics, gradients,
bubbles, or liquid physics. Authored sprites remain visible beneath the optional overlays, so shader
failure cannot make rewards invisible or uncollectable. Adding another item requires profile and layer
data rather than another rendering system.

F2 toggles a character-art lab with non-canonical 16×20 player, lunger, and adult flasher-coward
silhouette fixtures plus the approved 32×32 Dink Tank and Goon King, all displayed at exact 3×
nearest-neighbor scale. Their stepped four-frame motion
only moves, leans, or squashes each complete sprite; it does not animate detached details or affect
gameplay entities. Editable SVG sources and deterministic ImageMagick render scripts live under
`game/art/characters/` and `game/art/items/`.

Dialogue uses a renderer-independent validated graph model with typed dialogue, node, speaker, and
flag IDs. It supports queued non-blocking barks, combat-pausing conversations, conditional choices,
one-shot requests, and persistent flags. Conversations may only set or clear dialogue flags; they
cannot directly rewrite combat, room, or inventory state. Presentation and the deliberately
non-canonical developer fixture are separate from the dialogue runtime, leaving a narrow boundary for
future authored content or cosmetic companion reactions.

The combat sandbox now generates bounded deterministic grid floors with reciprocal doors, dead ends,
a safe start, a guarded reward, a one-use one-health respite, a farthest-room boss, locked exits during
combat, and a minimap. Floors grow from nine to thirteen rooms. Encounter budgets, compositions,
health, and downtime scale to a hard-capped eighth difficulty tier; telegraph timings and a four-enemy
limit preserve readability after the endless difficulty plateau. Room traversal,
visited/cleared state, and uncollected reward state are held in a renderer-independent Rust model;
returning to a cleared room does not respawn its encounter, and an item left behind remains available.
Generated rooms select from a small set of handcrafted, door-compatible graybox templates: open,
central cover, twin pillars, split lanes, and a dedicated boss arena. Twin-pillar rooms and boss
arenas feature oversized stone penis monuments: fixed 20×40 pixel art, a six-color stone palette,
and integer-scaled clusters over visible rectangular plinths that mark their collision footprints.
They block movement, projectiles, and sightlines; the center lane and routes to all doors stay open.
The first F12 Combat Lab encounter previews the tall pair, and both boss previews include four
smaller monuments. Players, enemies, projectiles, and knockback respect template obstacles.
Active runs are persisted only at stable room boundaries and
item transactions using a checksummed two-slot journal. A torn newest write falls back to the previous
valid generation, while extraction and death write a newer tombstone so stale runs cannot reappear.
Save schemas are exact and intentionally have no legacy migration path while the game is undeployed.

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
