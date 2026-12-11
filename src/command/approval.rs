//! Approval commands: list pending approvals, decide them, and audit past decisions.

use crate::{
    command::prelude::*,
    conversation::{
        ApprovalDecision, ApprovalProvenance, ConversationError,
        commands::{append_turn_outcome, conversation_error},
    },
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("approval", "/approval", ArgumentCount::Exactly(0), |_| {
        Command::Approval(ApprovalCommand::List)
    }),
    spec(
        "approval list",
        "/approval list",
        ArgumentCount::Exactly(0),
        |_| Command::Approval(ApprovalCommand::List),
    ),
    spec(
        "approval audit",
        "/approval audit [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Approval(ApprovalCommand::Audit {
                window: args.first(),
                all_users: false,
            })
        },
    ),
    spec(
        "approval status",
        "/approval status [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Approval(ApprovalCommand::Audit {
                window: args.first(),
                all_users: true,
            })
        },
    ),
    spec(
        "approve",
        "/approve [approval-id]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Approval(ApprovalCommand::Decide {
                approval_id: args.first(),
                decision: ApprovalDecision::Approve,
            })
        },
    ),
    spec(
        "reject",
        "/reject [approval-id]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Approval(ApprovalCommand::Decide {
                approval_id: args.first(),
                decision: ApprovalDecision::Reject,
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ApprovalCommand {
    List,
    Audit {
        window: Option<String>,
        all_users: bool,
    },
    Decide {
        approval_id: Option<String>,
        decision: ApprovalDecision,
    },
}

impl ApprovalCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::List => "ListApprovals",
            Self::Audit { .. } => "ApprovalAudit",
            Self::Decide { .. } => "DecideApproval",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List | Self::Audit { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: ApprovalCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        ApprovalCommand::List => {
            let approvals = services
                .pending_approvals(user, context.now)
                .await
                .map_err(conversation_error)?;
            if approvals.is_empty() {
                Ok(display("No actions are waiting for approval."))
            } else {
                Ok(CommandOutcome {
                    approvals: crate::command::presentation::approvals(
                        approvals,
                        user.timezone,
                        context.now,
                    ),
                    ..CommandOutcome::default()
                })
            }
        }
        ApprovalCommand::Audit { window, all_users } => {
            if all_users && !user.is_admin() {
                return Ok(forbidden(
                    "Only administrators can view system approval events.",
                ));
            }
            let (days, label) = match window.as_deref().unwrap_or("7d") {
                "24h" => (1, "24h"),
                "7d" => (7, "7d"),
                "30d" => (30, "30d"),
                _ => return Ok(approval_audit_usage(all_users)),
            };
            let events = services
                .approval_audit(user, all_users, days, context.now)
                .await
                .map_err(conversation_error)?;
            Ok(display(crate::command::presentation::approval_audit(
                &events,
                label,
                all_users,
                user.timezone,
                context.now,
            )))
        }
        ApprovalCommand::Decide {
            approval_id,
            decision,
        } => {
            let Some(approval_id) = approval_id.filter(|id| valid_uuid(id)) else {
                return Ok(validation(
                    "Usage: /approve <approval-id> or /reject <approval-id>",
                ));
            };
            let result = match services
                .decide_approval(
                    user,
                    &approval_id,
                    decision,
                    ApprovalProvenance {
                        identity_id: user.identity_id.clone(),
                        transport: user.principal.transport.clone(),
                        method: context.approval_method,
                    },
                    context.now,
                )
                .await
            {
                Ok(result) => result,
                Err(ConversationError::ApprovalUnavailable) => {
                    return Ok(conflict(
                        "That approval is unavailable or was already decided.",
                    ));
                }
                Err(error) => return Err(conversation_error(error)),
            };
            let mut outcome = if result.approved {
                mutated("Action approved.")
            } else {
                mutated("Action rejected or expired.")
            };
            if let Some(turn) = result.outcome {
                append_turn_outcome(&mut outcome, turn, user.timezone, context.now);
            }
            Ok(outcome)
        }
    }
}

pub(crate) fn approval_audit_usage(all_users: bool) -> CommandOutcome {
    validation(if all_users {
        "Usage: /approval status [24h|7d|30d]"
    } else {
        "Usage: /approval audit [24h|7d|30d]"
    })
}
