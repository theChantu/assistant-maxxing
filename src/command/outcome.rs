use std::{error::Error, fmt};

use crate::api_token::ApiTokenSecret;

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct PlainDisplay {
    pub(crate) messages: Vec<String>,
    pub(crate) onboarding_link: Option<OnboardingLink>,
    pub(crate) api_token: Option<PresentedApiToken>,
}

impl fmt::Debug for PlainDisplay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PlainDisplay")
            .field("message_count", &self.messages.len())
            .field("has_onboarding_link", &self.onboarding_link.is_some())
            .field("has_api_token", &self.api_token.is_some())
            .finish()
    }
}

impl PlainDisplay {
    pub(crate) fn one(message: impl Into<String>) -> Self {
        Self {
            messages: vec![message.into()],
            onboarding_link: None,
            api_token: None,
        }
    }

    pub(crate) fn render(&self) -> String {
        let mut output = self.messages.join("\n\n");
        if let Some(link) = &self.onboarding_link {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str("Invitation token: ");
            output.push_str(&link.token);
        }
        if let Some(api_token) = &self.api_token {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str("API token: ");
            output.push_str(api_token.token.expose());
        }
        output
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OnboardingLink {
    pub(crate) token: String,
}

impl fmt::Debug for OnboardingLink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OnboardingLink")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PresentedApiToken {
    pub(crate) token: ApiTokenSecret,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PresentedApproval {
    pub(crate) id: String,
    pub(crate) display: PlainDisplay,
}

impl fmt::Debug for PresentedApproval {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PresentedApproval")
            .field("id", &self.id)
            .field("display", &self.display)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NeutralArtifact {
    pub(crate) file_name: String,
    pub(crate) media_type: String,
    pub(crate) bytes: Vec<u8>,
}

impl fmt::Debug for NeutralArtifact {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NeutralArtifact")
            .field("file_name", &self.file_name)
            .field("media_type", &self.media_type)
            .field("bytes", &"[REDACTED]")
            .field("size_bytes", &self.bytes.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CommandStatus {
    #[default]
    Success,
    Validation,
    Forbidden,
    NotFound,
    Conflict,
    InputTooLarge,
}

impl CommandStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Validation => "validation",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::InputTooLarge => "input_too_large",
        }
    }

    pub(crate) const fn permits_mutation_retry(self) -> bool {
        matches!(
            self,
            Self::Validation
                | Self::Forbidden
                | Self::NotFound
                | Self::Conflict
                | Self::InputTooLarge
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum TerminalView {
    #[default]
    Chat,
    Docs,
    Models,
    Confirmation,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct CommandOutcome {
    pub(crate) terminal_view: TerminalView,
    pub(crate) credential_prompt: Option<String>,
    pub(crate) model_choices: Vec<(String, String)>,
    /// Shown instead of the full display by clients that render `model_choices` as a menu,
    /// so the menu does not repeat a list already written in the text.
    pub(crate) menu_text: Option<String>,
    pub(crate) display: PlainDisplay,
    pub(crate) approvals: Vec<PresentedApproval>,
    pub(crate) artifact: Option<NeutralArtifact>,
    pub(crate) status: CommandStatus,
    pub(crate) mutation_performed: bool,
}

impl fmt::Debug for CommandOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandOutcome")
            .field("display", &self.display)
            .field("approvals", &self.approvals)
            .field("artifact", &self.artifact)
            .field("status", &self.status)
            .field("mutation_performed", &self.mutation_performed)
            .finish()
    }
}

impl CommandOutcome {
    pub(crate) fn display(message: impl Into<String>) -> Self {
        Self {
            display: PlainDisplay::one(message),
            ..Self::default()
        }
    }

    pub(crate) fn with_status(message: impl Into<String>, status: CommandStatus) -> Self {
        Self {
            display: PlainDisplay::one(message),
            status,
            ..Self::default()
        }
    }

    pub(crate) fn mutation(message: impl Into<String>) -> Self {
        Self {
            display: PlainDisplay::one(message),
            mutation_performed: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandErrorCode {
    InputTooLarge,
    Forbidden,
    NotFound,
    Conflict,
    Unavailable,
    Internal,
}

impl CommandErrorCode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::InputTooLarge => "input_too_large",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandErrorClass {
    InputTooLarge,
    Forbidden,
    NotFound,
    Conflict,
    Dependency,
    Internal,
}

pub(crate) struct CommandError {
    code: CommandErrorCode,
    class: CommandErrorClass,
    safe_message: &'static str,
    source: Box<dyn Error + Send + Sync>,
}

impl CommandError {
    pub(crate) fn input_too_large(
        safe_message: &'static str,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            code: CommandErrorCode::InputTooLarge,
            class: CommandErrorClass::InputTooLarge,
            safe_message,
            source: Box::new(source),
        }
    }

    pub(crate) fn internal(source: impl Error + Send + Sync + 'static) -> Self {
        Self {
            code: CommandErrorCode::Internal,
            class: CommandErrorClass::Internal,
            safe_message: "Something went wrong. Please try again.",
            source: Box::new(source),
        }
    }

    pub(crate) fn forbidden(
        safe_message: &'static str,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            code: CommandErrorCode::Forbidden,
            class: CommandErrorClass::Forbidden,
            safe_message,
            source: Box::new(source),
        }
    }

    pub(crate) fn not_found(
        safe_message: &'static str,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            code: CommandErrorCode::NotFound,
            class: CommandErrorClass::NotFound,
            safe_message,
            source: Box::new(source),
        }
    }

    pub(crate) fn unavailable(
        safe_message: &'static str,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            code: CommandErrorCode::Unavailable,
            class: CommandErrorClass::Dependency,
            safe_message,
            source: Box::new(source),
        }
    }

    pub(crate) fn conflict(
        safe_message: &'static str,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            code: CommandErrorCode::Conflict,
            class: CommandErrorClass::Conflict,
            safe_message,
            source: Box::new(source),
        }
    }

    pub(crate) const fn code(&self) -> CommandErrorCode {
        self.code
    }

    pub(crate) const fn class(&self) -> CommandErrorClass {
        self.class
    }

    pub(crate) const fn safe_message(&self) -> &'static str {
        self.safe_message
    }
}

impl fmt::Debug for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandError")
            .field("code", &self.code.as_str())
            .field("class", &self.class)
            .field("safe_message", &self.safe_message)
            .field("source", &"[REDACTED]")
            .finish()
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.safe_message)
    }
}

impl Error for CommandError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

pub(crate) fn display(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::display(message)
}

pub(crate) fn validation(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::Validation)
}

pub(crate) fn forbidden(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::Forbidden)
}

pub(crate) fn not_found(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::NotFound)
}

pub(crate) fn conflict(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::Conflict)
}

pub(crate) fn input_too_large(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::InputTooLarge)
}

pub(crate) fn mutated(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::mutation(message)
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use crate::api_token::ApiTokenSecret;

    use super::{
        CommandError, CommandErrorClass, CommandErrorCode, CommandStatus, OnboardingLink,
        PlainDisplay, PresentedApiToken,
    };

    #[test]
    fn plain_rendering_has_a_transport_neutral_invite_fallback() {
        let display = PlainDisplay {
            messages: vec!["Invitation created.".into()],
            onboarding_link: Some(OnboardingLink {
                token: "secret".into(),
            }),
            api_token: None,
        };

        assert_eq!(
            display.render(),
            "Invitation created.\nInvitation token: secret"
        );
    }

    #[test]
    fn redacts_invitation_secrets_from_nested_debug_output() {
        let display = PlainDisplay {
            messages: Vec::new(),
            onboarding_link: Some(OnboardingLink {
                token: "secret-invitation".into(),
            }),
            api_token: None,
        };

        let output = format!("{display:?}");
        assert!(output.contains("has_onboarding_link: true"));
        assert!(!output.contains("secret-invitation"));
    }

    #[test]
    fn redacts_api_token_secrets_from_nested_debug_output() {
        let display = PlainDisplay {
            messages: vec!["Token created.".into()],
            onboarding_link: None,
            api_token: Some(PresentedApiToken {
                token: ApiTokenSecret::from_test_value("secret-api-token"),
            }),
        };

        let output = format!("{display:?}");
        assert!(output.contains("has_api_token: true"));
        assert!(!output.contains("secret-api-token"));
    }

    #[test]
    fn outcome_and_approval_debug_redact_all_display_content() {
        let sentinel = "sentinel-private-memory";
        let outcome = super::CommandOutcome {
            display: PlainDisplay::one(sentinel),
            approvals: vec![super::PresentedApproval {
                id: "approval-safe-id".to_owned(),
                display: PlainDisplay::one(sentinel),
            }],
            ..Default::default()
        };

        let debug = format!("{outcome:?}");
        assert!(!debug.contains(sentinel));
        assert!(debug.contains("approval-safe-id"));
    }

    #[test]
    fn command_errors_expose_stable_safe_metadata() {
        let sentinel = "sentinel-source-secret";
        let error = CommandError::internal(std::io::Error::other(sentinel));

        assert_eq!(error.code(), CommandErrorCode::Internal);
        assert_eq!(error.code().as_str(), "internal");
        assert_eq!(error.class(), CommandErrorClass::Internal);
        assert_eq!(error.to_string(), "Something went wrong. Please try again.");
        let debug = format!("{error:?}");
        let simulated_log = format!(
            "code={} class={:?} message={}",
            error.code().as_str(),
            error.class(),
            error.safe_message()
        );
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(sentinel));
        assert!(!simulated_log.contains(sentinel));
        assert_eq!(error.source().unwrap().to_string(), sentinel);
    }

    #[test]
    fn all_error_codes_are_stable_snake_case_values() {
        let values = [
            CommandErrorCode::InputTooLarge,
            CommandErrorCode::Forbidden,
            CommandErrorCode::NotFound,
            CommandErrorCode::Conflict,
            CommandErrorCode::Unavailable,
            CommandErrorCode::Internal,
        ];

        assert_eq!(
            values.map(CommandErrorCode::as_str),
            [
                "input_too_large",
                "forbidden",
                "not_found",
                "conflict",
                "unavailable",
                "internal"
            ]
        );
    }

    #[test]
    fn all_command_statuses_are_stable_snake_case_values() {
        assert_eq!(
            [
                CommandStatus::Success,
                CommandStatus::Validation,
                CommandStatus::Forbidden,
                CommandStatus::NotFound,
                CommandStatus::Conflict,
                CommandStatus::InputTooLarge,
            ]
            .map(CommandStatus::as_str),
            [
                "success",
                "validation",
                "forbidden",
                "not_found",
                "conflict",
                "input_too_large",
            ]
        );
    }
}
