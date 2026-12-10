//! Model commands: choose a model, and manage model sources and the model catalog.

use chrono::Utc;

use crate::{
    command::{
        catalog::{
            complete_model_alias, complete_model_use, complete_provider, complete_provider_second,
            complete_setup_target,
        },
        prelude::*,
    },
    model::{ModelCapabilities, NewModelProfile, NewProvider, ProviderKind, catalog::CatalogError},
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "provider",
        "/provider",
        ArgumentCount::Exactly(0),
        |_| Command::Model(ModelCommand::ListProviders),
    ),
    spec(
        "provider list",
        "/provider list",
        ArgumentCount::Exactly(0),
        |_| Command::Model(ModelCommand::ListProviders),
    ),
    spec(
        "model",
        "/model",
        ArgumentCount::Exactly(0),
        |_| Command::Model(ModelCommand::List),
    ),
    spec(
        "model list",
        "/model list",
        ArgumentCount::Exactly(0),
        |_| Command::Model(ModelCommand::List),
    ),
    spec(
        "model browse",
        "/model browse [source] [--refresh] [--tools] [page=N] [search phrase]",
        ArgumentCount::Any,
        |args| Command::Model(ModelCommand::Browse { arguments: args.text() }),
    )
    .with_completion(complete_provider),
    spec(
        "model use",
        "/model use <source> <model-id|choice> [alias] [context=N] [output=N] [caps=text,tools,...]",
        ArgumentCount::Any,
        |args| Command::Model(ModelCommand::Use { arguments: args.text() }),
    )
    .with_completion(complete_model_use),
    spec(
        "model set",
        "/model set <alias>",
        ArgumentCount::AtMost(1),
        |args| Command::Model(ModelCommand::Select { alias: args.first() }),
    )
    .with_completion(complete_model_alias),
    spec(
        "model reset",
        "/model reset",
        ArgumentCount::Exactly(0),
        |_| Command::Model(ModelCommand::Reset),
    ),
    spec(
        "model catalog",
        "/model catalog",
        ArgumentCount::Exactly(0),
        |_| Command::Model(ModelCommand::Catalog),
    ),
    spec(
        "setup",
        "/setup [target]",
        ArgumentCount::AtMost(1),
        |args| Command::Model(ModelCommand::Setup { target: args.first() }),
    )
    .with_completion(complete_setup_target),
    spec(
        "provider add",
        "/provider add <name> <kind> <base-url> [api-key-env|none]",
        ArgumentCount::AtMost(4),
        |args| Command::Model(ModelCommand::AddProvider { arguments: args.text() }),
    ),
    spec(
        "provider disable",
        "/provider disable <name>",
        ArgumentCount::AtMost(1),
        |args| Command::Model(ModelCommand::DisableProvider { name: args.first() }),
    )
    .with_completion(complete_provider),
    spec(
        "model add",
        "/model add <alias> <provider> <model-id> <capabilities> <context> <max-output>",
        ArgumentCount::AtMost(6),
        |args| Command::Model(ModelCommand::Add { arguments: args.text() }),
    )
    .with_completion(complete_provider_second),
    spec(
        "model default",
        "/model default <alias>",
        ArgumentCount::AtMost(1),
        |args| Command::Model(ModelCommand::SetDefault { alias: args.first() }),
    )
    .with_completion(complete_model_alias),
    spec(
        "model disable",
        "/model disable <alias>",
        ArgumentCount::AtMost(1),
        |args| Command::Model(ModelCommand::Disable { alias: args.first() }),
    )
    .with_completion(complete_model_alias),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ModelCommand {
    ListProviders,
    List,
    Browse { arguments: String },
    Use { arguments: String },
    Select { alias: Option<String> },
    Reset,
    Catalog,
    AddProvider { arguments: String },
    DisableProvider { name: Option<String> },
    Setup { target: Option<String> },
    Add { arguments: String },
    SetDefault { alias: Option<String> },
    Disable { alias: Option<String> },
}

impl ModelCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::ListProviders => "ListProviders",
            Self::List => "ListModels",
            Self::Browse { .. } => "BrowseModels",
            Self::Use { .. } => "UseDiscoveredModel",
            Self::Select { .. } => "SelectModel",
            Self::Reset => "ResetModelSelection",
            Self::Catalog => "ListModelCatalog",
            Self::AddProvider { .. } => "AddProvider",
            Self::DisableProvider { .. } => "DisableProvider",
            Self::Setup { .. } => "Setup",
            Self::Add { .. } => "AddModel",
            Self::SetDefault { .. } => "SetDefaultModel",
            Self::Disable { .. } => "DisableModel",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::ListProviders
            | Self::Setup { .. }
            | Self::Browse { .. }
            | Self::List
            | Self::Catalog => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

fn model_confirmation(alias: &str, display: String) -> CommandOutcome {
    CommandOutcome {
        terminal_view: crate::command::outcome::TerminalView::Confirmation,
        menu_text: Some(format!("Switched to {alias}.")),
        ..mutated(display)
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: ModelCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        ModelCommand::ListProviders => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let providers = services.list_providers(user).await.map_err(catalog_error)?;
            Ok(display(format!(
                "{}\nSet up or replace a key in the terminal: /setup <source>",
                crate::model::presentation::providers(&providers)
            )))
        }
        ModelCommand::List => {
            let models = services
                .selectable_models(user)
                .await
                .map_err(catalog_error)?;
            let mut text = crate::model::presentation::selectable_models(&models);
            if user.is_admin() {
                text.push_str("\nBrowse models by source: /model browse");
            }
            let mut outcome = display(text);
            outcome.terminal_view = crate::command::outcome::TerminalView::Models;
            outcome.menu_text =
                Some(crate::model::presentation::selectable_models_heading(&models).to_owned());
            if user.is_admin() {
                outcome
                    .model_choices
                    .push(("Browse provider catalogs".into(), "/model browse".into()));
            }
            outcome.model_choices.extend(models.models.iter().map(|m| {
                (
                    crate::model::presentation::selectable_model(m),
                    format!("/model set {}", m.alias),
                )
            }));
            Ok(outcome)
        }
        ModelCommand::Browse { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden(
                    "Only administrators can browse provider catalogs.",
                ));
            }
            let mut fields = arguments.split_whitespace();
            let Some(source) = fields.next() else {
                let sources = services.list_providers(user).await.map_err(catalog_error)?;
                let choices = sources
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| (p.label(), format!("/model browse {}", p.name)))
                    .collect::<Vec<_>>();
                let lines = choices
                    .iter()
                    .map(|(label, command)| format!("{label}: {command}"))
                    .collect::<Vec<_>>();
                let mut outcome =
                    display(format!("Choose a configured source:\n{}", lines.join("\n")));
                outcome.menu_text = Some("Choose a configured source:".into());
                outcome.terminal_view = crate::command::outcome::TerminalView::Models;
                outcome.model_choices = choices;
                return Ok(outcome);
            };
            let mut refresh = false;
            let mut tools = false;
            let mut page = 1usize;
            let mut terms = Vec::new();
            for field in fields {
                match field {
                    "--refresh" => refresh = true,
                    "--tools" => tools = true,
                    _ if field.starts_with("page=") => {
                        let Some(n) = field[5..].parse::<usize>().ok().filter(|n| *n > 0) else {
                            return Ok(validation("Use page=1 or higher."));
                        };
                        page = n;
                    }
                    _ => terms.push(field),
                }
            }
            match services
                .browse_models(user, source, refresh, context.now)
                .await
            {
                Ok(list) => {
                    let enabled = services
                        .selectable_models(user)
                        .await
                        .map_err(catalog_error)?;
                    let label = services
                        .list_providers(user)
                        .await
                        .map_err(catalog_error)?
                        .into_iter()
                        .find(|provider| provider.name == source)
                        .map_or_else(|| source.to_owned(), |provider| provider.label());
                    Ok(crate::model::presentation::discovered_models(
                        source,
                        &label,
                        &list,
                        &terms.join(" "),
                        tools,
                        page,
                        &enabled,
                    ))
                }
                Err(error) => catalog_failure(error),
            }
        }
        ModelCommand::Use { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can enable models."));
            }
            let mut fields = arguments.split_whitespace().peekable();
            let (Some(source), Some(choice)) = (fields.next(), fields.next()) else {
                return Ok(validation(
                    "/model use <source> <model-id|choice> [alias] [context=N] [output=N] [caps=text,tools,...]",
                ));
            };
            let alias = fields.next_if(|field| !field.contains('='));
            let Some(options) = crate::model::discovery::Overrides::parse(fields) else {
                return Ok(validation(
                    "Invalid options. Use context=N, output=N, or caps=text,tools,...",
                ));
            };
            match services
                .enable_model_choice(user, source, choice, alias, options, context.now)
                .await
            {
                Ok(alias) => Ok(model_confirmation(
                    &alias,
                    format!(
                        "Enabled and selected {alias} from {source}. The deployment default is unchanged."
                    ),
                )),
                Err(error) => catalog_failure(error),
            }
        }
        ModelCommand::Select { alias } => {
            let Some(alias) = alias else {
                return Ok(validation("Usage: /model set <alias>"));
            };
            match services.select_model(user, &alias, context.now).await {
                Ok(()) => Ok(model_confirmation(
                    &alias,
                    format!("Model selected: {alias}"),
                )),
                Err(CatalogError::ModelUnavailable) => Ok(not_found(
                    "That model alias is unavailable. Use /model to see available choices.",
                )),
                Err(error) => Err(catalog_error(error)),
            }
        }
        ModelCommand::Reset => {
            services
                .reset_model_selection(user, context.now)
                .await
                .map_err(catalog_error)?;
            Ok(mutated(
                "Model selection reset. You now follow the administrator default.",
            ))
        }
        ModelCommand::Catalog => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let (default, models) = services.model_catalog(user).await.map_err(catalog_error)?;
            Ok(display(crate::model::presentation::model_catalog(
                &default, &models,
            )))
        }
        ModelCommand::Setup { target } => {
            let providers = services.list_providers(user).await;
            let providers = match providers {
                Ok(values) => values,
                Err(error) => return catalog_failure(error),
            };
            let mut targets = crate::model::ModelProvider::setup_targets(&providers).into_iter();
            let Some(target) = target else {
                let choices: Vec<_> = targets
                    .map(|(name, provider)| (provider.setup_label(name), format!("/setup {name}")))
                    .collect();
                let mut text = String::from("Choose a setup target:");
                for (label, command) in &choices {
                    text.push_str(&format!("\n{label}: {command}"));
                }
                if choices.is_empty() {
                    text.push_str("\nNo enabled providers. Add one with /provider add.");
                }
                let mut outcome = display(text);
                outcome.menu_text = Some("Choose a setup target:".into());
                outcome.model_choices = choices;
                return Ok(outcome);
            };
            let Some((_, provider)) = targets.find(|(name, _)| *name == target) else {
                return Ok(not_found(
                    "Unknown setup target. Run /setup to see available choices.",
                ));
            };
            if provider.kind == ProviderKind::ChatGpt {
                if context.origin.source.transport != crate::transport::Transport::terminal() {
                    return Ok(validation(
                        "Open the local terminal and run /setup chatgpt to sign in.",
                    ));
                }
                if let Err(message) = crate::model::chatgpt::login(provider, user.id).await {
                    return Ok(validation(message));
                }
                let list = match services
                    .browse_models(user, &provider.name, true, Utc::now())
                    .await
                {
                    Ok(list) => list,
                    Err(error) => return catalog_failure(error),
                };
                let enabled = services
                    .selectable_models(user)
                    .await
                    .map_err(catalog_error)?;
                let mut outcome = crate::model::presentation::discovered_models(
                    &provider.name,
                    &provider.label(),
                    &list,
                    "",
                    false,
                    1,
                    &enabled,
                );
                let connected = "Connected to your ChatGPT plan. Choose a model below. Manage usage: https://chatgpt.com/settings/usage";
                outcome.display.messages.insert(0, connected.into());
                if let Some(menu) = &mut outcome.menu_text {
                    *menu = format!("{connected}\n\n{menu}");
                }
                return Ok(outcome);
            }
            let instructions = if provider.credential_id.is_some() {
                "A key is already saved. Enter a new key to replace it, or Esc to keep it."
            } else if provider.kind == ProviderKind::OpenRouter
                || provider.api_key_env.is_some()
                || provider.base_url.host_str() == Some("api.groq.com")
            {
                "Enter the provider's API key for chat."
            } else {
                "If your endpoint requires a bearer API key, enter it. For a keyless endpoint, press Esc; no setup is needed."
            };
            let mut outcome = display(format!(
                "Setup for {} at {}\n{instructions}\nUse the private prompt in the attached terminal. Never send a key as a command or chat message.",
                provider.name, provider.base_url
            ));
            outcome.credential_prompt = Some(provider.name.clone());
            Ok(outcome)
        }
        ModelCommand::AddProvider { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [name, kind, base_url, rest @ ..] = fields.as_slice() else {
                return Ok(validation(
                    "/provider add <name> <openrouter|openai_compatible> <base-url> [api-key-env|none]",
                ));
            };
            let api_key_env = rest.first().copied().unwrap_or("none");
            if api_key_env != "none" && std::env::var_os(api_key_env).is_none() {
                return Ok(validation(
                    "The API-key environment variable is not available to this process.",
                ));
            }
            let provider = ProviderKind::try_from(*kind)
                .ok()
                .zip(reqwest::Url::parse(base_url).ok())
                .and_then(|(kind, url)| {
                    NewProvider::new(
                        *name,
                        kind,
                        url,
                        (api_key_env != "none").then(|| api_key_env.to_owned()),
                    )
                    .ok()
                });
            let Some(provider) = provider else {
                return Ok(validation("Provider configuration is invalid."));
            };
            match services.add_provider(user, &provider, context.now).await {
                Ok(()) => Ok(mutated(format!(
                    "Provider added. If it requires an API key, run /setup {name} in the terminal."
                ))),
                Err(error) => catalog_failure(error),
            }
        }
        ModelCommand::DisableProvider { name } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let Some(name) = name else {
                return Ok(validation("/provider disable <name>"));
            };
            match services.disable_provider(user, &name, context.now).await {
                Ok(()) => Ok(mutated("Provider disabled.")),
                Err(error) => catalog_failure(error),
            }
        }
        ModelCommand::Add { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [
                alias,
                provider,
                model_id,
                capabilities,
                context_window,
                max_output_tokens,
            ] = fields.as_slice()
            else {
                return Ok(validation(
                    "/model add <alias> <provider> <model-id> <capabilities> <context> <max-output>",
                ));
            };
            let model = ModelCapabilities::parse(capabilities)
                .ok()
                .zip(positive_u32(context_window))
                .zip(positive_u32(max_output_tokens))
                .and_then(|((capabilities, context_window), max_output_tokens)| {
                    NewModelProfile::new(
                        *alias,
                        *provider,
                        *model_id,
                        capabilities,
                        context_window,
                        max_output_tokens,
                    )
                    .ok()
                });
            let Some(model) = model else {
                return Ok(validation("Model configuration is invalid."));
            };
            match services.add_model(user, &model, context.now).await {
                Ok(()) => Ok(mutated("Model alias added.")),
                Err(error) => catalog_failure(error),
            }
        }
        ModelCommand::SetDefault { alias } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let Some(alias) = alias else {
                return Ok(validation("/model default <alias>"));
            };
            match services.set_default_model(user, &alias, context.now).await {
                Ok(()) => Ok(mutated("Default model updated.")),
                Err(error) => catalog_failure(error),
            }
        }
        ModelCommand::Disable { alias } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let Some(alias) = alias else {
                return Ok(validation("/model disable <alias>"));
            };
            match services.disable_model(user, &alias, context.now).await {
                Ok(()) => Ok(mutated("Model alias disabled.")),
                Err(error) => catalog_failure(error),
            }
        }
    }
}

pub(crate) fn catalog_failure(error: CatalogError) -> Result<CommandOutcome, CommandError> {
    match error {
        CatalogError::DiscoveryUnavailable(reason) => Err(CommandError::unavailable(reason, error)),
        CatalogError::Discovery(message) => Ok(validation(message)),
        CatalogError::NotFound => Ok(not_found("Catalog entry was not found.")),
        CatalogError::CannotDisableDefault => Ok(conflict(
            "The active default model or its provider cannot be disabled.",
        )),
        CatalogError::Forbidden => Ok(forbidden("Only administrators can manage models.")),
        CatalogError::InvalidConfiguration(_) => {
            Ok(validation("Catalog configuration is invalid."))
        }
        error => Err(catalog_error(error)),
    }
}

pub(crate) fn catalog_error(error: CatalogError) -> CommandError {
    match error {
        CatalogError::NotFound | CatalogError::ModelUnavailable => {
            CommandError::not_found("Catalog entry was not found.", error)
        }
        CatalogError::Forbidden => {
            CommandError::forbidden("Only administrators can manage models.", error)
        }
        _ => CommandError::internal(error),
    }
}
