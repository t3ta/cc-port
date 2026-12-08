use std::{borrow::Cow, collections::BTreeMap};

use ccport_proxy::{
    CatalogSnapshot, EffortCapabilities, ModelAvailability, ModelEntry, ModelVisibility,
    ProfileRoutingPolicy, ProviderId,
};

use super::argv::ClaudeArgs;
use crate::{
    diagnostic::{CliError, Result},
    profile::ResolvedLaunch,
};

pub(crate) struct ModelPlan {
    pub(crate) main: String,
    pub(crate) small: String,
    pub(crate) initial_routes: [String; 2],
    pub(crate) subagent: Option<String>,
    pub(crate) fable: String,
    pub(crate) opus: String,
    pub(crate) sonnet: String,
    pub(crate) haiku: String,
    pub(crate) fallback: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) context: Option<u32>,
    pub(crate) compact: Option<u32>,
    pub(crate) glm_compact_windows: BTreeMap<String, u32>,
}

pub(crate) fn resolve_model<'a>(
    policy: &ProfileRoutingPolicy,
    catalog: &'a CatalogSnapshot,
    id: &str,
) -> Result<Cow<'a, ModelEntry>> {
    let usable = |entry: &ModelEntry| {
        policy.allowed.contains(&entry.provider)
            && policy.bindings.get(&entry.provider) == Some(&entry.credential_profile)
            && entry.availability != ModelAvailability::Unavailable
    };
    let first_openai = || {
        catalog.entries().iter().find(|entry| {
            entry.provider == ccport_proxy::ProviderId::OpenAi
                && entry.visibility == ModelVisibility::Listed
                && usable(entry)
        })
    };
    if id == "auto" {
        return first_openai().map(Cow::Borrowed).ok_or_else(|| CliError::invalid(
            "no_openai_models",
            "No eligible OpenAI model is available. Sign in with ChatGPT and refresh the model list with ccport models --refresh",
        ));
    }
    let entry = catalog.resolve_effective(id).map_err(|_| {
        if id.starts_with("openai:") && first_openai().is_none() {
            CliError::invalid(
                "no_openai_models",
                "No cached OpenAI models are available. Sign in with ChatGPT or run 'ccport models --refresh'",
            )
        } else {
            CliError::invalid(
                "unknown_model",
                "The selected slot’s model is not in the local catalog",
            )
        }
    })?;
    if !usable(entry.as_ref()) {
        return Err(CliError::invalid(
            "model_not_available",
            "The model is not available on the selected profile’s route",
        ));
    }
    Ok(entry)
}

pub(crate) fn resolve(
    policy: &ProfileRoutingPolicy,
    catalog: &CatalogSnapshot,
    options: &ResolvedLaunch,
    args: &ClaudeArgs,
) -> Result<ModelPlan> {
    let resolve = |id: &str| resolve_model(policy, catalog, id);
    let [main, subagent, small, fable, opus, sonnet, haiku] = options.slots.assignments();
    let main = resolve(main.effective)?;
    let small = resolve(small.effective)?;
    let subagent = subagent
        .inherited_from
        .is_none()
        .then(|| resolve(subagent.effective))
        .transpose()?;
    let resolve_named = |slot: crate::profile::SlotAssignment<'_>| {
        resolve(slot.effective).map_err(|error| error.with_safe_detail(slot.name))
    };
    let fable = resolve_named(fable)?;
    let opus = resolve_named(opus)?;
    let sonnet = resolve_named(sonnet)?;
    let haiku = resolve_named(haiku)?;
    let fallback = args.fallback.as_deref().map(resolve).transpose()?;
    if fallback.as_deref().is_some_and(|entry| {
        entry.provider != main.provider || entry.credential_profile != main.credential_profile
    }) {
        return Err(CliError::invalid(
            "cross_provider_fallback",
            "A fallback cannot change the provider or credential binding",
        ));
    }
    let selected = [
        Some(main.as_ref()),
        Some(small.as_ref()),
        subagent.as_deref(),
        fallback.as_deref(),
        Some(fable.as_ref()),
        Some(opus.as_ref()),
        Some(sonnet.as_ref()),
        Some(haiku.as_ref()),
    ];
    let effort = options
        .effort
        .as_deref()
        .or((options.mode == crate::profile::LaunchMode::Direct).then_some("high"))
        .filter(|value| *value != "none");
    if let Some(effort) = effort {
        let supports = |entry: &ModelEntry| matches!(&entry.capabilities.effort, EffortCapabilities::Levels { supported, .. } if supported.iter().any(|item| item.id.as_str() == effort));
        if !selected.into_iter().flatten().all(supports) {
            return Err(CliError::invalid(
                "unsupported_effort",
                "This effort level is not supported by the selected slots. Choose compatible models or use --effort none",
            ));
        }
    }
    // Older clients and explicit global overrides still need a common safe window.
    let active = catalog
        .entries()
        .iter()
        .filter(|entry| {
            entry.visibility == ModelVisibility::Listed
                && entry.availability != ModelAvailability::Unavailable
                && policy.bindings.get(&entry.provider) == Some(&entry.credential_profile)
        })
        .chain(selected.into_iter().flatten());
    let id = |entry: &ModelEntry| {
        if options.mode == crate::profile::LaunchMode::Direct {
            entry.upstream_id.clone()
        } else {
            entry.public_id.as_str().to_owned()
        }
    };
    let model_scoped = policy.allowed.len() == 1
        && policy.allowed.contains(&ProviderId::Glm)
        && options.context.is_none()
        && options.compact.is_none();
    let mut glm_compact_windows = BTreeMap::new();
    let mut context = None;
    let mut compact = None;
    let mut unknown_window = false;
    for entry in active {
        let capabilities = &entry.capabilities;
        let Some(max_context) = capabilities.max_context_tokens.map(|n| n.get()) else {
            unknown_window = true;
            continue;
        };
        let reserve = capabilities
            .max_output_tokens
            .map_or_else(|| max_context.div_ceil(5), |n| n.get());
        let safe_input = max_context
            .checked_sub(reserve)
            .filter(|n| *n > 0)
            .ok_or_else(invalid_window)?;
        let input = capabilities
            .max_input_tokens
            .map_or(safe_input, |n| n.get().min(safe_input));
        let recommended = capabilities
            .auto_compact_window
            .map_or_else(|| max_context.saturating_sub(max_context / 5), |n| n.get())
            .min(input);
        context = Some(context.map_or(max_context, |prior: u32| prior.min(max_context)));
        compact = Some(compact.map_or(recommended, |prior: u32| prior.min(recommended)));
        if model_scoped {
            glm_compact_windows.insert(id(entry), recommended);
        }
    }
    if unknown_window {
        // Do not fabricate a narrow window (e.g. 128k/100k) when models such as Claude or
        // OpenAI SIWC do not publish an exact context limit; let Claude Code manage the window
        // unless the user sets an explicit override.
        context = None;
        compact = None;
    }
    if let Some(value) = options.context {
        context = Some(match context {
            Some(known) if value > known => return Err(invalid_window()),
            _ => value,
        });
        compact = compact.map(|known| known.min(value));
    }
    if let Some(value) = options.compact {
        let bound = compact.or(context);
        compact = Some(match bound {
            Some(known) if value > known => return Err(invalid_window()),
            _ => value,
        });
    }
    if options.mode != crate::profile::LaunchMode::Direct {
        let aliases = catalog.aliases().filter_map(|(alias, entry)| {
            glm_compact_windows
                .get(entry.public_id.as_str())
                .map(|&window| (alias.to_owned(), window))
        });
        let aliases: Vec<_> = aliases.collect();
        glm_compact_windows.extend(aliases);
    }
    let main_id = id(&main);
    let small_id = id(&small);
    let initial_routes = [route_label(&main, &main_id), route_label(&small, &small_id)];
    Ok(ModelPlan {
        main: main_id,
        small: small_id,
        initial_routes,
        subagent: subagent.as_deref().map(id),
        fable: id(&fable),
        opus: id(&opus),
        sonnet: id(&sonnet),
        haiku: id(&haiku),
        fallback: fallback.as_deref().map(id),
        effort: effort.map(str::to_owned),
        context,
        compact,
        glm_compact_windows,
    })
}

fn route_label(entry: &ModelEntry, child_id: &str) -> String {
    let mut target = format!("{}:{}", entry.provider, entry.upstream_id);
    if child_id != entry.upstream_id && child_id != target {
        target.push_str(&format!(" (child model: {child_id})"));
    }
    target
}

fn invalid_window() -> CliError {
    CliError::invalid(
        "unsafe_context_window",
        "The requested window exceeds the safe limit in the local catalog",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config,
        launch::argv,
        profile::{ConfigMode, LaunchMode},
    };
    use ccport_proxy::{
        EffortLevel, Freshness, ModelCapabilities, ModelLane, ModelSource, PublicModelId,
    };
    use std::{collections::BTreeMap, num::NonZeroU32};

    #[test]
    fn falls_back_to_the_legacy_roles_and_checks_the_named_slots_effort_and_limits() {
        let root = tempfile::tempdir().unwrap();
        let loaded = config::load(&root.path().join("config.toml")).unwrap();
        let profile = loaded.config.get("mixed").unwrap();
        let policy = profile.policy("mixed").unwrap();
        let entries = [
            ("openai:gpt-6.2-sol", 300_000, 40_000, true),
            ("openai:gpt-6-luna", 250_000, 30_000, true),
            ("claude-opus-5-5", 200_000, 32_000, true),
            ("glm:glm-5-turbo", 90_000, 25_000, false),
        ]
        .into_iter()
        .map(|(name, context, max_output, high)| {
            let id = PublicModelId::new(name).unwrap();
            let provider = id.provider();
            ModelEntry {
                public_id: id,
                provider,
                upstream_id: name.split_once(':').map_or(name, |(_, id)| id).to_owned(),
                credential_profile: policy.bindings[&provider].clone(),
                availability: ModelAvailability::Ready,
                lane: ModelLane::Native,
                service_tier: None,
                source: ModelSource::BuiltIn,
                freshness: Freshness::BuiltIn,
                visibility: ModelVisibility::Listed,
                capabilities: ModelCapabilities {
                    max_context_tokens: NonZeroU32::new(context),
                    max_output_tokens: NonZeroU32::new(max_output),
                    effort: if high {
                        EffortCapabilities::Levels {
                            default: None,
                            supported: vec![EffortLevel {
                                id: "high".parse().unwrap(),
                                description: None,
                            }],
                        }
                    } else {
                        EffortCapabilities::Unsupported
                    },
                    ..ModelCapabilities::default()
                },
            }
        })
        .collect();
        let catalog = CatalogSnapshot::new(1, entries, BTreeMap::new()).unwrap();
        let mut options = ResolvedLaunch {
            mode: LaunchMode::Proxy,
            config_mode: ConfigMode::Isolated,
            slots: crate::profile::Slots {
                main: "auto".into(),
                small: "openai:gpt-6-luna".into(),
                ..profile.slots().clone()
            },
            effort: Some("high".to_owned()),
            context: None,
            compact: None,
            auto_compact: None,
            share_sessions: None,
        };
        let args = argv::inspect(vec![], root.path(), false).unwrap();
        let plan = resolve(&policy, &catalog, &options, &args).unwrap();
        assert_eq!(plan.main, "openai:gpt-6.2-sol");
        assert_eq!(plan.fable, plan.main);
        assert_eq!(plan.opus, plan.main);
        assert_eq!(plan.sonnet, plan.main);
        assert_eq!(plan.haiku, plan.small);
        assert!(plan.subagent.is_none());
        options.slots.subagent = "claude-opus-5-5".into();
        let plan = resolve(&policy, &catalog, &options, &args).unwrap();
        assert_eq!(plan.sonnet, "claude-opus-5-5");
        options.slots.haiku = Some("glm:glm-5-turbo".into());
        let error = resolve(&policy, &catalog, &options, &args)
            .err()
            .expect("named slot must support high");
        assert_eq!(error.document()["error"]["code"], "unsupported_effort");
        options.effort = Some("none".into());
        let plan = resolve(&policy, &catalog, &options, &args).unwrap();
        assert_eq!(plan.haiku, "glm:glm-5-turbo");
        assert_eq!((plan.context, plan.compact), (Some(90_000), Some(65_000)));
    }

    #[test]
    fn mixed_with_unpublished_windows_does_not_inject_artificial_clamp() {
        let root = tempfile::tempdir().unwrap();
        let loaded = config::load(&root.path().join("config.toml")).unwrap();
        let profile = loaded.config.get("mixed").unwrap();
        let policy = profile.policy("mixed").unwrap();
        let make_entry = |name: &str, max_context: Option<u32>| {
            let id = PublicModelId::new(name).unwrap();
            let provider = id.provider();
            ModelEntry {
                public_id: id,
                provider,
                upstream_id: name.split_once(':').map_or(name, |(_, id)| id).to_owned(),
                credential_profile: policy.bindings[&provider].clone(),
                availability: ModelAvailability::Ready,
                lane: ModelLane::Native,
                service_tier: None,
                source: ModelSource::BuiltIn,
                freshness: Freshness::BuiltIn,
                visibility: ModelVisibility::Listed,
                capabilities: ModelCapabilities {
                    max_context_tokens: max_context.and_then(NonZeroU32::new),
                    ..ModelCapabilities::default()
                },
            }
        };
        let catalog = CatalogSnapshot::new(
            1,
            vec![
                make_entry("claude-opus-5-5", None),
                make_entry("openai:gpt-6.2-sol", None),
                make_entry("glm:glm-5.4", Some(200_000)),
            ],
            BTreeMap::new(),
        )
        .unwrap();
        let mut options = ResolvedLaunch {
            mode: LaunchMode::Proxy,
            config_mode: ConfigMode::Isolated,
            slots: crate::profile::Slots {
                main: "claude-opus-5-5".into(),
                small: "glm:glm-5.4".into(),
                ..profile.slots().clone()
            },
            effort: None,
            context: None,
            compact: None,
            auto_compact: None,
            share_sessions: None,
        };
        let args = argv::inspect(vec![], root.path(), false).unwrap();
        let plan = resolve(&policy, &catalog, &options, &args).unwrap();
        assert_eq!((plan.context, plan.compact), (None, None));

        options.context = Some(256_000);
        options.compact = Some(200_000);
        let plan = resolve(&policy, &catalog, &options, &args).unwrap();
        assert_eq!((plan.context, plan.compact), (Some(256_000), Some(200_000)));

        options.compact = Some(300_000);
        assert!(resolve(&policy, &catalog, &options, &args).is_err());
    }
}
