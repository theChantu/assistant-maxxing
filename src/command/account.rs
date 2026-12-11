//! Account commands: invitations, API tokens, and disabling users.

use crate::{
    api_token::{ApiTokenError, ApiTokenId},
    command::{
        outcome::{OnboardingLink, PlainDisplay, PresentedApiToken},
        prelude::*,
    },
    identity::IdentityError,
    transport::{ExternalId, Principal, Transport},
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("invite", "/invite", ArgumentCount::Exactly(0), |_| {
        Command::Account(AccountCommand::Invite)
    }),
    spec(
        "token create",
        "/token create <label>",
        ArgumentCount::Any,
        |args| Command::Account(AccountCommand::CreateToken { label: args.text() }),
    ),
    spec("token", "/token", ArgumentCount::Exactly(0), |_| {
        Command::Account(AccountCommand::ListTokens)
    }),
    spec(
        "token list",
        "/token list",
        ArgumentCount::Exactly(0),
        |_| Command::Account(AccountCommand::ListTokens),
    ),
    spec(
        "token revoke",
        "/token revoke <id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Account(AccountCommand::RevokeToken {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "disable",
        "/disable <telegram-user-id>",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Account(AccountCommand::DisableUser {
                external_id: args.first(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum AccountCommand {
    Invite,
    CreateToken { label: String },
    ListTokens,
    RevokeToken { arguments: String },
    DisableUser { external_id: Option<String> },
}

impl AccountCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Invite => "CreateInvite",
            Self::CreateToken { .. } => "CreateApiToken",
            Self::ListTokens => "ListApiTokens",
            Self::RevokeToken { .. } => "RevokeApiToken",
            Self::DisableUser { .. } => "DisableUser",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::ListTokens => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: AccountCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        AccountCommand::Invite => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can create invitations."));
            }
            let invite = services
                .create_invite(user, context.now)
                .await
                .map_err(identity_error)?;
            Ok(CommandOutcome {
                display: PlainDisplay {
                    messages: vec![format!(
                        "One-time invitation (expires {}):",
                        crate::command::readable::short_time(
                            invite.expires_at,
                            user.timezone,
                            context.now
                        )
                    )],
                    onboarding_link: Some(OnboardingLink {
                        token: invite.token,
                    }),
                    api_token: None,
                },
                mutation_performed: true,
                ..CommandOutcome::default()
            })
        }
        AccountCommand::CreateToken { label } => {
            if label.is_empty() {
                return Ok(validation("Usage: /token create <label>"));
            }
            let created = match services.create_api_token(user, &label, context.now).await {
                Ok(created) => created,
                Err(ApiTokenError::InvalidLabel) => {
                    return Ok(validation(
                        "Token labels must be 1-100 characters without control characters.",
                    ));
                }
                Err(ApiTokenError::ActiveTokenLimit) => {
                    return Ok(conflict(
                        "You already have 5 active API tokens. Revoke one before creating another.",
                    ));
                }
                Err(error) => return Err(api_token_error(error)),
            };
            Ok(CommandOutcome {
                display: PlainDisplay {
                    messages: vec![format!(
                        "API token created: {} (expires {}). This secret is shown only once.",
                        crate::command::presentation::one_line(&created.metadata.label),
                        crate::command::readable::short_time(
                            created.metadata.expires_at,
                            user.timezone,
                            context.now
                        )
                    )],
                    onboarding_link: None,
                    api_token: Some(PresentedApiToken {
                        token: created.token,
                    }),
                },
                mutation_performed: true,
                ..CommandOutcome::default()
            })
        }
        AccountCommand::ListTokens => {
            let tokens = services
                .list_api_tokens(user)
                .await
                .map_err(api_token_error)?;
            Ok(CommandOutcome {
                window: Some(crate::command::presentation::api_token_window(
                    &tokens,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::command::presentation::api_tokens(
                    &tokens,
                    user.timezone,
                    context.now,
                ))
            })
        }
        AccountCommand::RevokeToken { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /token revoke <id> confirm"));
            };
            let Ok(id) = ApiTokenId::try_from(*id) else {
                return Ok(validation("Usage: /token revoke <id> confirm"));
            };
            match services.revoke_api_token(user, id, context.now).await {
                Ok(()) => Ok(mutated("API token revoked.")),
                Err(ApiTokenError::NotFound) => Ok(not_found("API token not found.")),
                Err(error) => Err(api_token_error(error)),
            }
        }
        AccountCommand::DisableUser { external_id } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can disable users."));
            }
            let Some(external_id) = external_id.and_then(|value| ExternalId::new(value).ok())
            else {
                return Ok(validation("Usage: /disable <telegram-user-id>"));
            };
            let principal = Principal::new(Transport::telegram(), external_id);
            let Some(target) = services
                .resolve_principal(&principal)
                .await
                .map_err(identity_error)?
            else {
                return Ok(not_found("No registered user has that Telegram ID."));
            };
            match services.disable_user(user, &target, context.now).await {
                Ok(()) => Ok(mutated("User disabled.")),
                Err(IdentityError::Forbidden) => Ok(forbidden("That user cannot be disabled.")),
                Err(error) => Err(identity_error(error)),
            }
        }
    }
}

pub(crate) fn identity_error(error: IdentityError) -> CommandError {
    match error {
        IdentityError::Forbidden => {
            CommandError::forbidden("This operation is not permitted.", error)
        }
        _ => CommandError::internal(error),
    }
}

pub(crate) fn api_token_error(error: ApiTokenError) -> CommandError {
    match error {
        ApiTokenError::NotFound => CommandError::not_found("API token not found.", error),
        ApiTokenError::Forbidden => {
            CommandError::forbidden("This operation is not permitted.", error)
        }
        _ => CommandError::internal(error),
    }
}
