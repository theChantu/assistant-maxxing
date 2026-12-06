# ChatGPT’s plan for Assistant Maxxing

**Recommendation:** Make it easy to turn a useful conversation into a routine the owner understands. Start with one task: “Do this overdue-todo review every Friday at four, but only tell me if something is overdue.”

**Why start here:** Assistant Maxxing already has scheduled routines, per-routine tool scopes, authenticated terminal and Telegram access, durable delivery, and owner approvals. The friction is getting from a successful conversation to the right settings. One small example: the [terminal command catalog](src/command/catalog.rs) omits `tools=<scope>` from the `/routine_create` hint, while the [executor](src/command/executor.rs) accepts and documents it. A user can miss a permission control even when looking in the right place.

## What informed the plan

This is a comparison of published documentation and source, not a hands-on benchmark. “Hermes” means Nous Research’s Hermes Agent.

| Reference | Useful idea | How I would apply it |
| --- | --- | --- |
| [OpenCode: Plan agent](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/plugin/plan.ts) | Planning has enforced limits on what the agent can change. | Previewing a routine cannot schedule it, deliver a notification, or queue a proposed action. |
| [OpenClaw: heartbeat](https://docs.openclaw.ai/gateway/heartbeat) | A check can succeed without interrupting the user. | Let the owner distinguish “always send my Friday briefing” from “only tell me if something is overdue.” |
| [Hermes Agent: skills and `/learn`](https://github.com/NousResearch/hermes-agent/blob/main/website/docs/user-guide/features/skills.md) | The user can turn a procedure they just worked through into something reusable. | Save a reviewed routine definition. The reusable part is “review overdue todos,” not the transcript or this week’s list. |
| [Home Assistant: automation traces](https://www.home-assistant.io/docs/automation/troubleshooting/) | Users can find which condition stopped a run or which action failed. | Show why a routine sent a message, stayed quiet, or failed using recorded run state rather than a model-generated explanation. |

## The first experience

After a useful todo review, the owner asks to repeat it. The assistant offers an editable draft:

> **Friday overdue review** · Fridays at 4:00 PM · *owner’s configured time zone*  
> Checks your open todos for overdue items. Messages you on Telegram only when it finds one.  
> Cannot change todos or set reminders.  
> **Save routine** · **Edit** · **Discard**

Show the actual time zone, next occurrence, and linked destination. If “this” could refer to more than one task, ask which one. If the request needs data the routine cannot access, say so before offering to save. Never silently drop a requested step. In a terminal-only setup, offer the durable terminal inbox.

## Delivery order

1. **Measure the current workflow and fix the command hint.** Ask someone to create the Friday review using the existing interface. Record where they need help, whether they find read-only scope, and whether they can predict what will happen. Count setup friction separately from behavior the current system cannot express.
2. **Prototype preview and save for this one review.** Map the request to a bounded routine definition and render the preview from the same validated fields the runtime would save. Confirm through the existing owner-scoped service. An edit requires a fresh preview; a duplicate confirmation creates one routine. Discarding it leaves nothing scheduled. Keep the first review strictly read-only.
3. **Make silence trustworthy.** The [current routine system](README.md#autonomous-routines) snapshots at most 20 open todos. Check for eligible overdue items across the owner’s todos *before* limiting the displayed results. Use that check, rather than model prose, to decide whether to notify. A failed or incomplete check must never be reported as “nothing overdue.”
4. **Explain the last run where the owner looks.** In the Routines view, distinguish “checked Friday at 4:00; nothing overdue,” “found overdue work; notification delivered,” and “check failed.” A received notification should link back to the same owner-visible run. Reuse durable run and delivery state; keep telemetry content-free.

Use the existing scheduling, approval, and delivery paths throughout. Preserve authentication, owner isolation, atomic transitions, idempotency, bounded retries, and restart recovery. Keep calendar access read-only for supported interactive use and unavailable to routines. The game companion is outside this plan.

## How I’d decide whether to expand it

- **Usability:** Compare the same setup task before and after. Can a person save the intended routine unaided, identify its destination and permissions, and later explain a quiet run? Record completion, time, and permission misunderstandings without recording conversation text.
- **Correctness:** Exercise an empty list, one overdue item beyond the first 20 open todos, an interrupted check, duplicate confirmation, and restart during delivery. Verify the expected state in each case, including the existing at-least-once delivery semantics.
- **Value:** After two scheduled reviews, ask whether the owner wants to keep the routine and whether either notification was unnecessary. A saved routine alone is weak evidence; choosing to keep it after experiencing both its behavior and its limits is more informative.

If setup gets easier and people keep the review, extend the same preview to a second, owner-chosen workflow. If setup succeeds but the reviews aren’t useful, change the task before expanding the mechanism. I would defer a skill marketplace, generated scripts, and additional messaging channels until there is a recurring task that actually needs them.
