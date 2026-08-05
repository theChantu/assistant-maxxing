use teloxide::prelude::{Bot, Message, Requester};

use crate::{
    identity::User,
    model::{
        ModelCapabilities, NewModelProfile, NewProvider, ProviderKind,
        catalog::{CatalogError, ModelCatalogStore},
    },
};

use super::TelegramError;

pub(super) async fn list_providers(
    bot: &Bot,
    message: &Message,
    catalog: &ModelCatalogStore,
    user: &User,
) -> Result<(), TelegramError> {
    if !require_admin(bot, message, user).await? {
        return Ok(());
    }

    let providers = catalog.list_providers(user.id).await?;
    let response = providers
        .into_iter()
        .map(|provider| {
            format!(
                "{}: {} {} ({})",
                provider.name,
                provider.kind.as_str(),
                provider.base_url,
                if provider.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    bot.send_message(
        message.chat.id,
        if response.is_empty() {
            "No model providers are configured.".to_owned()
        } else {
            response
        },
    )
    .await?;

    Ok(())
}

pub(super) async fn list_models(
    bot: &Bot,
    message: &Message,
    catalog: &ModelCatalogStore,
    user: &User,
) -> Result<(), TelegramError> {
    if !require_admin(bot, message, user).await? {
        return Ok(());
    }

    let default = catalog.default_model().await?;
    let models = catalog.list_models(user.id).await?;
    let response = models
        .into_iter()
        .map(|model| {
            let marker = if model.alias == default.alias {
                "default"
            } else if model.enabled && model.provider.enabled {
                "enabled"
            } else {
                "disabled"
            };
            format!(
                "{}: {}/{} [{}] ({marker})",
                model.alias,
                model.provider.name,
                model.model_id,
                model.capabilities.names().join(",")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    bot.send_message(message.chat.id, response).await?;

    Ok(())
}

pub(super) async fn add_provider(
    bot: &Bot,
    message: &Message,
    catalog: &ModelCatalogStore,
    user: &User,
    arguments: &str,
) -> Result<(), TelegramError> {
    if !require_admin(bot, message, user).await? {
        return Ok(());
    }

    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    let [name, kind, base_url, api_key_env] = fields.as_slice() else {
        return send_usage(
            bot,
            message,
            "/provider_add <name> <openrouter|openai_compatible> <base-url> <api-key-env|none>",
        )
        .await;
    };
    if *api_key_env != "none" && std::env::var_os(api_key_env).is_none() {
        return send_usage(
            bot,
            message,
            "The API-key environment variable is not available to this process.",
        )
        .await;
    }
    let provider = match ProviderKind::try_from(*kind)
        .ok()
        .zip(reqwest::Url::parse(base_url).ok())
        .and_then(|(kind, url)| {
            NewProvider::new(
                *name,
                kind,
                url,
                (*api_key_env != "none").then(|| (*api_key_env).to_owned()),
            )
            .ok()
        }) {
        Some(provider) => provider,
        None => return send_usage(bot, message, "Provider configuration is invalid.").await,
    };

    match catalog
        .add_provider(user.id, &provider, chrono::Utc::now())
        .await
    {
        Ok(()) => bot.send_message(message.chat.id, "Provider added.").await?,
        Err(error) => return send_catalog_failure(bot, message, error).await,
    };
    Ok(())
}

pub(super) async fn disable_provider(
    bot: &Bot,
    message: &Message,
    catalog: &ModelCatalogStore,
    user: &User,
    name: Option<&str>,
) -> Result<(), TelegramError> {
    if !require_admin(bot, message, user).await? {
        return Ok(());
    }
    let Some(name) = name else {
        return send_usage(bot, message, "/provider_disable <name>").await;
    };

    match catalog
        .disable_provider(user.id, name, chrono::Utc::now())
        .await
    {
        Ok(()) => {
            bot.send_message(message.chat.id, "Provider disabled.")
                .await?
        }
        Err(error) => return send_catalog_failure(bot, message, error).await,
    };
    Ok(())
}

pub(super) async fn add_model(
    bot: &Bot,
    message: &Message,
    catalog: &ModelCatalogStore,
    user: &User,
    arguments: &str,
) -> Result<(), TelegramError> {
    if !require_admin(bot, message, user).await? {
        return Ok(());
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
        return send_usage(
            bot,
            message,
            "/model_add <alias> <provider> <model-id> <capabilities> <context|none> <max-output|none>",
        )
        .await;
    };
    let parsed = ModelCapabilities::parse(capabilities)
        .ok()
        .zip(optional_u32(context_window))
        .zip(optional_u32(max_output_tokens))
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
    let Some(model) = parsed else {
        return send_usage(bot, message, "Model configuration is invalid.").await;
    };

    match catalog.add_model(user.id, &model, chrono::Utc::now()).await {
        Ok(()) => {
            bot.send_message(message.chat.id, "Model alias added.")
                .await?
        }
        Err(error) => return send_catalog_failure(bot, message, error).await,
    };
    Ok(())
}

pub(super) async fn set_default_model(
    bot: &Bot,
    message: &Message,
    catalog: &ModelCatalogStore,
    user: &User,
    alias: Option<&str>,
) -> Result<(), TelegramError> {
    if !require_admin(bot, message, user).await? {
        return Ok(());
    }
    let Some(alias) = alias else {
        return send_usage(bot, message, "/model_default <alias>").await;
    };

    match catalog
        .set_default_model(user.id, alias, chrono::Utc::now())
        .await
    {
        Ok(()) => {
            bot.send_message(message.chat.id, "Default model updated.")
                .await?
        }
        Err(error) => return send_catalog_failure(bot, message, error).await,
    };
    Ok(())
}

pub(super) async fn disable_model(
    bot: &Bot,
    message: &Message,
    catalog: &ModelCatalogStore,
    user: &User,
    alias: Option<&str>,
) -> Result<(), TelegramError> {
    if !require_admin(bot, message, user).await? {
        return Ok(());
    }
    let Some(alias) = alias else {
        return send_usage(bot, message, "/model_disable <alias>").await;
    };

    match catalog
        .disable_model(user.id, alias, chrono::Utc::now())
        .await
    {
        Ok(()) => {
            bot.send_message(message.chat.id, "Model alias disabled.")
                .await?
        }
        Err(error) => return send_catalog_failure(bot, message, error).await,
    };
    Ok(())
}

async fn require_admin(bot: &Bot, message: &Message, user: &User) -> Result<bool, TelegramError> {
    if user.is_admin() {
        Ok(true)
    } else {
        bot.send_message(message.chat.id, "Only administrators can manage models.")
            .await?;
        Ok(false)
    }
}

async fn send_usage(bot: &Bot, message: &Message, usage: &str) -> Result<(), TelegramError> {
    bot.send_message(message.chat.id, usage).await?;
    Ok(())
}

async fn send_catalog_failure(
    bot: &Bot,
    message: &Message,
    error: CatalogError,
) -> Result<(), TelegramError> {
    let response = match error {
        CatalogError::NotFound => "Catalog entry was not found.",
        CatalogError::CannotDisableDefault => {
            "The active default model or its provider cannot be disabled."
        }
        CatalogError::Forbidden => "Only administrators can manage models.",
        CatalogError::InvalidConfiguration(_) => "Catalog configuration is invalid.",
        _ => return Err(error.into()),
    };
    bot.send_message(message.chat.id, response).await?;
    Ok(())
}

fn optional_u32(value: &str) -> Option<Option<u32>> {
    if value == "none" {
        Some(None)
    } else {
        value.parse().ok().filter(|value| *value > 0).map(Some)
    }
}
