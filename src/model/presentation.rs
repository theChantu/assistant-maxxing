//! How model command results are shown to the owner.

use chrono::{DateTime, Utc};

use crate::model::{ModelProfile, ModelProvider, catalog::SelectableModels};

pub(crate) fn providers(providers: &[ModelProvider]) -> String {
    if providers.is_empty() {
        return "No model providers are configured.".to_owned();
    }
    providers
        .iter()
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
        .join("\n")
}

pub(crate) fn selectable_models(models: &SelectableModels) -> String {
    let choices = models
        .models
        .iter()
        .map(selectable_model)
        .collect::<Vec<_>>()
        .join("\n");
    format!("{}\n{choices}", selectable_models_heading(models))
}

pub(crate) const fn selectable_models_heading(models: &SelectableModels) -> &'static str {
    if models.selection_unavailable {
        "Your selected model is unavailable. Choose another with /model set <alias>, or use /model reset."
    } else if models.follows_default {
        "Available models (following administrator default):"
    } else {
        "Available models:"
    }
}

/// One model as listed by /model: alias, capabilities, and status markers.
pub(crate) fn selectable_model(model: &crate::model::catalog::SelectableModel) -> String {
    let mut markers = Vec::new();
    if model.unlisted {
        markers.push("not in latest provider list");
    }
    if model.is_current {
        markers.push("current");
    }
    if model.is_default {
        markers.push("default");
    }
    let marker = if markers.is_empty() {
        String::new()
    } else {
        format!(" ({})", markers.join(", "))
    };
    format!(
        "{} [{}]{marker}",
        model.alias,
        model.capabilities.names().join(",")
    )
}

/// One page of a source's models. `source` goes into the commands, `label` is what people read.
pub(crate) fn discovered_models(
    source: &str,
    label: &str,
    list: &crate::model::discovery::BrowseResult,
    query: &str,
    tools: bool,
    page: usize,
    enabled: &SelectableModels,
) -> crate::command::outcome::CommandOutcome {
    let query = query.to_lowercase();
    let matches: Vec<_> = list
        .models
        .iter()
        .filter(|m| {
            (!tools
                || m.capabilities
                    .as_deref()
                    .is_some_and(|s| s.split(',').any(|c| c == "tools")))
                && (m.id.to_lowercase().contains(&query)
                    || m.name
                        .as_ref()
                        .is_some_and(|n| n.to_lowercase().contains(&query)))
        })
        .collect();
    const PAGE_SIZE: usize = 6;
    let date = DateTime::<Utc>::from_timestamp(list.fetched_at, 0)
        .map(|d| d.to_rfc3339())
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{label} · {} matches · page {page}/{} · fetched {date}",
        matches.len(),
        matches.len().div_ceil(PAGE_SIZE).max(1)
    )];
    if let Some(warning) = list.warning {
        lines.push(format!(
            "Showing cached results: {warning} Retry: /model browse {source} --refresh"
        ));
    }
    let pages = matches.len().div_ceil(PAGE_SIZE);
    // A menu shows the summary lines and lists the models itself.
    let mut menu_lines = lines.clone();
    let mut choices = Vec::new();
    for m in matches
        .into_iter()
        .skip((page - 1).saturating_mul(PAGE_SIZE))
        .take(PAGE_SIZE)
    {
        let limit = |v: Option<u32>| {
            v.map(|n| n.to_string())
                .unwrap_or_else(|| "required".into())
        };
        let key = m.choice(source);
        let existing = enabled
            .models
            .iter()
            .find(|profile| profile.source == source && profile.model_id == m.id);
        let action = existing.map(|profile| format!("/model set {}", profile.alias));
        let details = format!(
            "{}{} | context={} output={} | {}",
            m.id,
            m.name
                .as_ref()
                .filter(|n| *n != &m.id)
                .map(|n| format!(" ({n})"))
                .unwrap_or_default(),
            limit(m.context),
            limit(m.output),
            m.capabilities
                .as_deref()
                .unwrap_or("capabilities unreported; defaults to text"),
        );
        choices.push((
            format!(
                "{details}{}",
                if action.is_some() { " | enabled" } else { "" }
            ),
            action
                .clone()
                .unwrap_or_else(|| format!("/model use {source} {key} ")),
        ));
        lines.push(format!(
            "{key}  {details}{}",
            action
                .map(|cmd| format!(" | already enabled: {cmd}"))
                .unwrap_or_default()
        ));
    }
    let usage = format!(
        "Enable and use: /model use {source} <model-id|choice> [alias] [context=N] [output=N] [caps=...]"
    );
    lines.push(usage.clone());
    menu_lines.push(usage);
    let filter = if tools { " --tools" } else { "" };
    if page < pages {
        choices.push((
            "Next page".into(),
            format!("/model browse {source}{filter} page={} {query}", page + 1),
        ));
    }
    if page > 1 {
        choices.push((
            "Previous page".into(),
            format!("/model browse {source}{filter} page={} {query}", page - 1),
        ));
    }
    choices.push((
        "Search this source".into(),
        format!("/model browse {source}{filter} "),
    ));
    choices.push((
        "Refresh from provider".into(),
        format!("/model browse {source}{filter} --refresh page={page} {query}"),
    ));
    let mut outcome = crate::command::outcome::CommandOutcome::display(lines.join("\n"));
    choices.push((
        "Set up provider credentials".into(),
        format!("/setup {source}"),
    ));
    outcome.model_choices = choices;
    outcome.terminal_view = crate::command::outcome::TerminalView::Models;
    outcome.menu_text = Some(menu_lines.join("\n"));
    outcome
}

pub(crate) fn model_catalog(default: &ModelProfile, models: &[ModelProfile]) -> String {
    models
        .iter()
        .map(|model| {
            let marker = if model.alias == default.alias {
                "default"
            } else if model.enabled && model.provider.enabled {
                "enabled"
            } else {
                "disabled"
            };
            format!(
                "{}: {} via {} [{}] ({marker})",
                model.alias,
                model.model_id,
                model.provider.label(),
                model.capabilities.names().join(",")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {

    use crate::model::{
        ModelCapabilities,
        catalog::{SelectableModel, SelectableModels},
    };

    use super::*;

    #[test]
    fn formats_only_safe_selectable_model_details() {
        let output = selectable_models(&SelectableModels {
            models: vec![SelectableModel {
                unlisted: false,
                alias: "companion".into(),
                source: "default".into(),
                model_id: "example".into(),
                capabilities: ModelCapabilities {
                    tools: true,
                    vision: true,
                    ..Default::default()
                },
                is_default: true,
                is_current: true,
            }],
            follows_default: true,
            selection_unavailable: false,
        });

        assert_eq!(
            output,
            "Available models (following administrator default):\ncompanion [text,tools,vision] (current, default)"
        );
        assert!(!output.contains("http"));
    }

    #[test]
    fn model_picker_filters_by_source_metadata_and_reuses_enabled_aliases() {
        use crate::model::discovery::{BrowseResult, Candidate};
        let supported = Candidate {
            id: "vendor/chat".into(),
            name: Some("Friendly model".into()),
            context: Some(8192),
            output: Some(512),
            capabilities: Some("text,tools".into()),
        };
        let list = BrowseResult {
            fetched_at: 0,
            models: vec![
                Candidate {
                    id: "unknown".into(),
                    capabilities: None,
                    ..supported.clone()
                },
                supported.clone(),
            ],
            warning: Some("Provider rate limited the request."),
        };
        let enabled = SelectableModels {
            models: vec![SelectableModel {
                source: "elsewhere".into(),
                model_id: supported.id.clone(),
                alias: "already".into(),
                capabilities: Default::default(),
                unlisted: false,
                is_current: true,
                is_default: true,
            }],
            follows_default: true,
            selection_unavailable: false,
        };
        let result = discovered_models("here", "here", &list, "FRIENDLY", true, 1, &enabled);
        assert!(result.display.render().contains("1 matches"));
        assert!(result.display.render().contains("Showing cached results"));
        assert_eq!(
            result.model_choices[0].1,
            format!("/model use here {} ", supported.choice("here"))
        );
        assert_eq!(
            result.model_choices[0].0,
            "vendor/chat (Friendly model) | context=8192 output=512 | text,tools"
        );
        let menu = result
            .menu_text
            .expect("browse results have a menu heading");
        assert!(menu.contains("1 matches") && menu.contains("Showing cached results"));
        assert!(
            !menu.contains("vendor/chat"),
            "the menu lists models itself"
        );
        let result = discovered_models("elsewhere", "elsewhere", &list, "chat", true, 1, &enabled);
        assert_eq!(result.model_choices[0].1, "/model set already");
        assert!(result.model_choices[0].0.ends_with(" | enabled"));
    }
}
