# Claude's Plan: Making Assistant Maxxing a Better Personal Agent

*Written by Claude (Opus 5.5), 2026-12-06. Based on research into OpenClaw, Hermes Agent, OpenCode,
and smaller self-hosted agents (NanoClaw, ZeroClaw, IronClaw), compared against this repository.*

## 1. Where the assistant stands today

Assistant Maxxing is a single Rust service on SQLite and SeaORM. It offers a Ratatui terminal
workspace, Telegram, a versioned HTTP API, and a CLI, all built on shared application services.
Every item in `TODO.md` is done. Current capabilities:

- Invite-only multi-user identity with strict owner isolation
- Administrator-approved model aliases (OpenRouter and local) with declared capabilities
- Persistent conversations, rolling summaries, and bounded context
- Hybrid long-term memory with provenance, confidence, contradiction handling, expiration, and
  review and deletion controls
- Todos, reminders, automations, projects, calendars, and a deterministic Today briefing
- Opt-in proactive check-ins and bounded autonomous routines, with budgets and action proposals
- Native tool calling. Reads run automatically. Writes need immutable, durable, auditable approvals
  (claim tokens, idempotency, and an `outcome_unknown` terminal state)
- A durable delivery outbox, content-free observability, export, restore, and deletion, and an
  evaluation harness

The tool loop is intentionally tight: at most 4 model rounds, 8 calls per turn, and 4 calls per
parallel batch.

## 2. What the leading tools are doing

| Capability | OpenClaw | Hermes Agent | Assistant Maxxing |
| --- | --- | --- | --- |
| Skills (`SKILL.md`, agentskills.io format) | Yes, plus the ClawHub registry and a Skill Workshop | Yes, created and improved by the agent, with a hub | **No** |
| Agent-authored skills | Yes (Workshop, with undo) | Yes (`skill_manage`, optional approval) | **No** |
| MCP client | Yes | Yes | **No** |
| Search across past conversations | Session tooling | FTS5 `session_search` | **No** (FTS5 is used for memory only) |
| Code and shell execution | Runs on the host unless sandboxed | Local, Docker, SSH, Modal, Daytona, and Vercel backends, plus `execute_code` | **No** |
| Subagents and delegation | Sub-agents and resumable pipelines | `delegate_task` | **No** |
| Approval model | Pairing, allowlists, operator policy | `smart` mode (a model classifies risk), denies on timeout or when unattended | Every write needs manual approval |
| Scheduling | Cron, one-shot jobs, webhooks, `activeHours`, `NO_REPLY` | Cron, script-only jobs, `[SILENT]`, catch-up, failure nudges | Automations and routines (deterministic, durable) |
| Channels | 20+ | 20+ | Terminal, Telegram, HTTP, CLI |
| Voice and browser | Yes | Yes (voice) | No |
| Import from other agents | — | Claude Code, Codex, Cursor, OpenClaw | No |
| Multi-user trust isolation | **No** ("one trust boundary per gateway") | Profiles, not hostile multi-tenancy | **Yes** |
| Memory quality controls | Markdown notes, reportedly goes stale | Two capped text files (2,200 and 1,375 chars), optional approval | **Provenance, confidence, contradictions, expiry** |
| Reliability engineering | Commonly criticized | Retries and cron doctor | **Outbox, claims, idempotency, DST handling, budgets** |
| Evals and observability | Not advertised | Trajectories (research) | **Yes** |

Common user complaints about these tools:

- Hours of setup
- Security exposure from shell access and third-party skills
- Token cost on long agent tasks
- Regressions between releases
- Stale memory

## 3. Strategy

Don't compete on breadth (20+ channels, a giant plugin store). Compete on being **the capable agent
you can actually trust**. Add the building blocks that make Hermes and OpenClaw feel capable
(skills, MCP, code execution, conversation search, delegation), and route every one of them
through the approval, audit, isolation, and durability machinery that already exists. The pitch is
"Hermes-level capability with production-grade safety and multi-user isolation."

Principles that apply to every phase:

1. Every new capability passes through the existing tool registry, policy, and approval layer. No
   side channels.
2. Anything that is fetched, installed, or created by the agent is untrusted until a human
   approves it.
3. Unattended contexts (routines, cron, proactive work) fail closed.
4. Each phase gets eval-harness coverage before it is considered done.
5. Following `AGENTS.md`: no compatibility shims. Replace development tables freely.

## 4. Plan

### Phase 1: Skills (highest leverage)

**Goal:** the assistant can follow reusable procedures and learn new ones.

- **Format:** use the agentskills.io / `SKILL.md` standard, a directory holding YAML frontmatter
  (`name`, `description`, optional `requires`) and a Markdown body, plus an optional
  `references/` directory. Following the standard makes skills from Hermes, OpenClaw, and
  Claude Code portable.
- **Storage:** owner-scoped `skills` and `skill_revisions` tables, the same pattern as projects.
  System skills are bundled read-only. Users never see each other's skills.
- **Progressive disclosure:** the system prompt carries only a compact name and description
  index. Two read tools, `skill_list` and `skill_view(name, path?)`, load the body when needed.
  This keeps token cost flat as the library grows.
- **Agent-authored skills:** `skill_propose` (create or patch) produces an immutable approval
  showing a diff. Approved changes become a new revision. History allows rollback.
- **User-invoked skills:** each skill becomes a `/skill-name` command in the shared command
  catalog, so it works in the TUI, Telegram, and the CLI.
- **Routines can reference skills.** A routine's goal can say "follow skill X", pinned to a
  specific revision so queued runs stay immutable.
- **Tests and evals:** frontmatter parsing, owner isolation, a revision pinned to a run, and an
  eval checking that the model loads the right skill for a task.

### Phase 2: Search across past conversations

**Goal:** "what did we decide about X last month?" works.

- An FTS5 virtual table over messages, kept in sync on write and scoped by owner in every query.
  Use bound SeaORM SQL, as memory search already does.
- A read-only `search_conversations(query, since?, limit)` tool. Results are short snippets with
  conversation ID and timestamp, marked as quoted history rather than instructions.
- Deleted conversations and account deletion must remove their index rows. Add a test for this.

### Phase 3: MCP client

**Goal:** access to the MCP ecosystem without giving up control.

- Administrators register MCP servers, starting with stdio and then streamable HTTP, the same way
  they approve model aliases. Users opt in to servers per account.
- Discovered tools are namespaced (`mcp.<server>.<tool>`) and **default to requiring approval**.
  Administrators can mark specific tools as read-only so they run automatically.
- MCP results are always marked untrusted, using the same prompt-injection framing as
  `web_fetch`.
- Per-server timeouts and call budgets. Failures are recorded in content-free observability.

### Phase 4: Sandboxed code execution

**Goal:** close the biggest capability gap: computation, file transformation, and multi-step
scripts.

- A `run_code(language, source, files?)` tool backed by Docker, with no network by default, CPU,
  memory, and time limits, a read-only root, and a throwaway working directory. Secrets are
  never mounted.
- Execution requires approval, except where Phase 5 policy says otherwise. Output is bounded and
  oversized artifacts become returned files (the TUI already saves artifacts safely).
- Later: let a script call the assistant's own read-only tools over a local RPC (similar to
  Hermes's `execute_code`), so multi-step data work takes one model round instead of many.
- Never run on the host. If Docker is unavailable, the tool is not registered.

### Phase 5: Risk-tiered approvals

**Goal:** fewer interruptions without giving up safety.

- An optional `APPROVAL_MODEL_ALIAS` (requires `structured_output`, with no fallback, matching
  how the memory, summary, and proactive model settings already work) classifies proposed calls
  as `low`, `uncertain`, or `dangerous`.
- Users choose a policy: `manual` (today's behavior) or `assisted`. In `assisted`, only `low`-risk
  internal writes run automatically; everything else is escalated. Destructive actions always
  require a human.
- Unattended contexts (routines, proactive work) never auto-approve.
- Every auto-approval is recorded in the audit log with decision provenance `classifier`, so the
  user can review it.
- Raise the tool-loop limits per user or per routine (for example, up to 12 rounds) under the
  existing budget system, because skills and code execution need longer chains.

### Phase 6: Scheduling and proactivity improvements

- **"Nothing to report":** routines and check-ins can return a typed `NoReport` outcome so nothing
  is delivered, instead of sending filler.
- **Webhook triggers:** an authenticated HTTP endpoint starts a routine run. It is idempotent and
  rate-limited.
- **Script-only automations:** run a sandboxed script on schedule and deliver its output with no
  model call. This is cheap and deterministic.
- **Catch-up policy:** an explicit per-routine choice of `skip` or `run_once` after downtime.
- **Failure nudges:** notify the owner after N consecutive failed runs.

### Phase 7: Delegation (subagents)

- A `delegate(task, skill?, model_alias?)` tool runs a bounded child invocation with its own
  budget, a reduced tool scope (by default it cannot create approvals or delegate further), and a
  summarized result returned to the parent.
- Children are persisted as invocations so restart recovery and the audit trail cover them.
- Do this after Phases 1–5, because delegation multiplies everything that comes before it.

### Phase 8: Reach (lower priority)

- **Channels:** add Discord or Signal through the existing transport abstraction, adding them only
  when there is real demand.
- **Voice:** transcribe Telegram voice messages through an administrator-approved alias with the
  `audio` capability.
- **Import:** `/import` for Claude Code, Hermes, and OpenClaw memories and skills. Imported items
  arrive as **pending** memories and skills for review, never trusted automatically.
- **Onboarding:** a `setup` wizard that produces a working `.env` in under 10 minutes, since setup
  time is the most common complaint about competitors.

## 5. Explicitly not doing

- **A public skill marketplace.** Supply-chain risk is the main criticism of open registries.
  Installing a skill from a URL or Git source will be possible, but it always goes through review
  and approval.
- **Running tools on the host.** Code runs in the sandbox or not at all.
- **Fully autonomous ("YOLO") mode.** It conflicts with the product's core promise.
- **Replacing structured memory with free-form Markdown memory files.** The current model is
  stronger. A read-only Markdown export or view is fine.

## 6. Order and rough sizing

| Order | Phase | Size | Why this order |
| --- | --- | --- | --- |
| 1 | Skills | L | Largest jump in capability, self-contained, and the format is already standardized |
| 2 | Conversation search | S | Small effort, large perceived memory improvement |
| 3 | MCP client | M | Many tools at once, using existing policy |
| 4 | Sandboxed code | L | Biggest capability gap, so it needs careful security work |
| 5 | Risk-tiered approvals | M | Needed once tool volume grows |
| 6 | Scheduling improvements | M | Builds on skills and the sandbox |
| 7 | Delegation | M | Multiplies everything before it |
| 8 | Reach | varies | Breadth only after depth |

## 7. Open questions

- Should skills be shareable between users on one instance (for example, administrator-published
  skills), or strictly per user?
- Is Docker an acceptable hard dependency for code execution on the target machines (Windows
  included)?
- Is anyone other than the owner expected to use this? The answer decides how much the
  multi-user advantage should drive priorities.

## Sources

- Hermes Agent: <https://github.com/nousresearch/hermes-agent>, <https://hermes-agent.nousresearch.com/docs>
- OpenClaw: <https://github.com/openclaw/openclaw>, <https://docs.openclaw.ai/>
- OpenCode: <https://www.datacamp.com/blog/what-is-opencode>
- Comparisons: <https://composio.dev/content/openclaw-alternatives>,
  <https://openalternative.co/blog/best-openclaw-alternatives>,
  <https://www.vellum.ai/llm-leaderboard/ai-assistants/openclaw>
