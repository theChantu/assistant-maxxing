//! How model command results are shown to the owner.

use chrono::{DateTime, Utc};

use crate::command::window::{After, Window, WindowAction, WindowItem};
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

/// Which of a source's models to show: those matching `query`, only those with tools if asked,
/// and which page of them.
pub(crate) struct ModelFilter<'a> {
    pub(crate) query: &'a str,
    pub(crate) tools: bool,
    pub(crate) page: usize,
}

/// One page of a source's models. `source` goes into the commands, `label` is what people read.
pub(crate) fn discovered_models(
    source: &str,
    label: &str,
    list: &crate::model::discovery::BrowseResult,
    filter: ModelFilter<'_>,
    enabled: &SelectableModels,
    timezone: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> crate::command::outcome::CommandOutcome {
    let ModelFilter { query, tools, page } = filter;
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
    let date = crate::command::readable::short_unix_time(list.fetched_at, timezone, now);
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
    let filter = if tools { " --tools" } else { "" };
    let mut window = Window::new(
        label,
        format!("/model browse {source}{filter} page={page} {query}"),
    )
    .intro(lines.join("\n"))
    .empty("No models match. Search again or refresh from the provider.");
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
        let capabilities = m
            .capabilities
            .as_deref()
            .unwrap_or("capabilities unreported; defaults to text");
        let mut item = WindowItem::new(m.id.clone())
            .meta(format!(
                "context {} · output {}",
                limit(m.context),
                limit(m.output)
            ))
            .detail(format!("Capabilities: {capabilities}"));
        if let Some(name) = m.name.as_ref().filter(|n| *n != &m.id) {
            item = item.detail(format!("Name: {name}"));
        }
        let action = match existing {
            Some(profile) => {
                item = item.detail(format!("Enabled as {}", profile.alias));
                WindowAction::new("Use", format!("/model set {}", profile.alias), After::Close)
            }
            None => WindowAction::new(
                "Enable and use",
                format!("/model use {source} {key} "),
                After::Close,
            )
            .asking(
                "Alias and limits, optional: alias context=N output=N caps=text,tools",
                "",
            ),
        };
        lines.push(format!(
            "{key}  {} | context={} output={} | {capabilities}{}",
            m.id,
            limit(m.context),
            limit(m.output),
            existing
                .map(|profile| format!(" | already enabled: /model set {}", profile.alias))
                .unwrap_or_default()
        ));
        window = window.item(item.action(action));
    }
    lines.push(format!(
        "Enable and use: /model use {source} <model-id|choice> [alias] [context=N] [output=N] [caps=...]"
    ));
    let page_item = |label: &str, page: usize| {
        WindowItem::new(label).action(WindowAction::new(
            label,
            format!("/model browse {source}{filter} page={page} {query}"),
            After::Replace,
        ))
    };
    if page < pages {
        window = window.item(page_item("Next page", page + 1));
    }
    if page > 1 {
        window = window.item(page_item("Previous page", page - 1));
    }
    window = window
        .item(
            WindowItem::new("Search this source").action(
                WindowAction::new(
                    "Search",
                    format!("/model browse {source}{filter} "),
                    After::Replace,
                )
                .asking("Search models", query.clone()),
            ),
        )
        .item(
            WindowItem::new("Refresh from provider").action(WindowAction::new(
                "Refresh",
                format!("/model browse {source}{filter} --refresh page={page} {query}"),
                After::Replace,
            )),
        )
        .item(
            WindowItem::new("Set up provider credentials").action(WindowAction::new(
                "Set up",
                format!("/setup {source}"),
                After::Close,
            )),
        );
    let mut outcome = crate::command::outcome::CommandOutcome::display(lines.join("\n"));
    outcome.window = Some(window);
    outcome
}

/// `/model` as a window: every model the owner can choose, and for administrators the way to
/// browse provider catalogs.
pub(crate) fn models_window(models: &SelectableModels, admin: bool) -> Window {
    let mut window = Window::new("Models", "/model")
        .intro(selectable_models_heading(models))
        .empty("No models are available yet.");
    for model in &models.models {
        let mut markers = Vec::new();
        if model.is_current {
            markers.push("current");
        }
        if model.is_default {
            markers.push("default");
        }
        if model.unlisted {
            markers.push("not in latest provider list");
        }
        let mut item = WindowItem::new(model.alias.clone())
            .meta(markers.join(" · "))
            .detail(format!("Source: {}", model.source))
            .detail(format!("Model: {}", model.model_id))
            .detail(format!(
                "Capabilities: {}",
                model.capabilities.names().join(", ")
            ));
        if !model.is_current {
            item = item.action(WindowAction::new(
                "Use",
                format!("/model set {}", model.alias),
                After::Close,
            ));
        }
        window = window.item(item);
    }
    if admin {
        window = window.item(
            WindowItem::new("Browse provider catalogs").action(WindowAction::new(
                "Browse",
                "/model browse",
                After::Open,
            )),
        );
    }
    window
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
        let filter = |query| ModelFilter {
            query,
            tools: true,
            page: 1,
        };
        let now = Utc::now();
        let result = discovered_models(
            "here",
            "here",
            &list,
            filter("FRIENDLY"),
            &enabled,
            chrono_tz::UTC,
            now,
        );
        crate::command::readable::assert_readable(&result.display.render());
        assert!(result.display.render().contains("1 matches"));
        assert!(result.display.render().contains("Showing cached results"));
        let window = result.window.expect("browse results open a window");
        crate::command::window::assert_commands_parse(&window);
        let first = &window.items[0];
        assert_eq!(first.label, "vendor/chat");
        assert_eq!(first.meta.as_deref(), Some("context 8192 · output 512"));
        assert!(first.detail.contains(&"Name: Friendly model".to_owned()));
        let enable = &first.actions[0];
        assert_eq!(
            enable.command,
            format!("/model use here {} ", supported.choice("here"))
        );
        assert!(enable.input.is_some(), "limits and an alias can be added");
        let intro = window.intro.expect("a summary above the models");
        assert!(intro.contains("1 matches") && intro.contains("Showing cached results"));
        assert!(
            !intro.contains("vendor/chat"),
            "the window lists models itself"
        );

        let result = discovered_models(
            "elsewhere",
            "elsewhere",
            &list,
            filter("chat"),
            &enabled,
            chrono_tz::UTC,
            now,
        );
        let window = result.window.unwrap();
        assert_eq!(window.items[0].actions[0].command, "/model set already");
        assert!(
            window.items[0]
                .detail
                .contains(&"Enabled as already".to_owned())
        );
    }
}
