use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, SystemTime},
};

use super::DynamicModelBinding;
use crate::providers::{
    glm,
    openai::storage::{CachedModel, PersistedModels},
};
use crate::{
    CatalogSnapshot, CredentialProfileId, Freshness, ModelAvailability, ModelCapabilities,
    ModelEntry, ModelLane, ModelSource, ModelVisibility, ProfileRoutingPolicy, ProviderId,
    ProxyError, PublicModelId, ServiceTier,
};

/// Local suffix for an OpenAI model served with the `priority` service tier.
const FAST_SUFFIX: &str = "-fast";

pub(crate) const CLAUDE_MODELS: &[&str] = &[
    "claude-fable-5-1",
    "claude-fable-5-2",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
];

pub(crate) fn build(
    policy: &ProfileRoutingPolicy,
    statuses: &BTreeMap<ProviderId, ModelAvailability>,
    claude_models: Option<&BTreeSet<PublicModelId>>,
    openai: Option<(&crate::OpenAiRegistrationBinding, &PersistedModels)>,
) -> Result<CatalogSnapshot, ProxyError> {
    let mut aliases = policy.aliases.clone();
    let mut entries = Vec::new();
    let mut dynamic_models = BTreeMap::new();
    for (&provider, profile) in &policy.bindings {
        let status = statuses[&provider];
        let dynamic_binding = || DynamicModelBinding {
            credential_profile: profile.clone(),
            availability: status,
        };
        match provider {
            ProviderId::OpenAi => {
                if let Some((_, cache)) = openai {
                    let age = SystemTime::now()
                        .duration_since(cache.observed_at)
                        .unwrap_or_default();
                    let freshness = if age > Duration::from_secs(24 * 60 * 60) {
                        Freshness::Stale { age }
                    } else {
                        Freshness::Fresh { age }
                    };
                    for (slug, row, tier) in openai_rows(cache) {
                        let id = PublicModelId::new(format!("openai:{slug}"))?;
                        entries.push(ModelEntry {
                            public_id: id,
                            provider,
                            upstream_id: row.slug.clone(),
                            credential_profile: profile.clone(),
                            lane: ModelLane::OpenAiResponses,
                            service_tier: tier,
                            capabilities: ModelCapabilities::default(),
                            availability: status,
                            source: ModelSource::OpenAiCache,
                            freshness,
                            visibility: ModelVisibility::Listed,
                        });
                    }
                }
            }
            ProviderId::Claude => {
                claude_entries(&mut entries, profile, status, policy, claude_models)?;
                if claude_models.is_none() {
                    dynamic_models.insert(provider, dynamic_binding());
                }
            }
            ProviderId::Glm => {
                let highspeed = policy
                    .aliases
                    .values()
                    .any(|id| id.as_str().strip_prefix("glm:") == Some(glm::HIGHSPEED_MODEL));
                let models = glm::catalog_entries(profile, status, highspeed)?;
                for entry in &models {
                    if entry.visibility == ModelVisibility::Listed {
                        add_alias(&mut aliases, &entry.upstream_id, entry.public_id.clone())?;
                    }
                }
                let binding = dynamic_binding();
                let targets: BTreeSet<_> = policy
                    .aliases
                    .values()
                    .filter(|id| id.provider() == ProviderId::Glm)
                    .filter(|id| !models.iter().any(|entry| &entry.public_id == *id))
                    .collect();
                entries.extend(
                    targets
                        .into_iter()
                        .filter_map(|id| binding.entry(id.clone())),
                );
                entries.extend(models);
                dynamic_models.insert(provider, binding);
            }
        }
    }
    // A configured OpenAI alias cannot extend the server's published model list.
    aliases.retain(|_, id| {
        id.provider() != ProviderId::OpenAi || entries.iter().any(|row| &row.public_id == id)
    });
    let mut snapshot = CatalogSnapshot::new(0, entries, aliases)?;
    snapshot.dynamic_models = dynamic_models;
    if let Some((binding, cache)) = openai {
        let names = openai_rows(cache)
            .into_iter()
            .map(|(slug, row, tier)| {
                let name = match tier {
                    Some(ServiceTier::Priority) => format!("{} (fast)", row.display_name),
                    _ => row.display_name.clone(),
                };
                Ok((PublicModelId::new(format!("openai:{slug}"))?, name))
            })
            .collect::<Result<_, ProxyError>>()?;
        snapshot.set_openai_models(binding.clone(), names);
    }
    Ok(snapshot)
}

/// Cached OpenAI models in server order, followed by `-fast` variants for models
/// with confirmed or unknown priority support. Variants come last so `auto` keeps
/// choosing the server's preferred standard model. A slug the server lists itself
/// keeps its meaning: no variant shadows it or is derived from it.
fn openai_rows(cache: &PersistedModels) -> Vec<(String, &CachedModel, Option<ServiceTier>)> {
    let listed: BTreeSet<&str> = cache.models.iter().map(|row| row.slug.as_str()).collect();
    let fast = cache.models.iter().filter_map(|row| {
        if row.supports_priority == Some(false) || row.slug.ends_with(FAST_SUFFIX) {
            return None;
        }
        let slug = format!("{}{FAST_SUFFIX}", row.slug);
        (!listed.contains(slug.as_str()) && crate::ids::model_slug(&slug)).then_some((
            slug,
            row,
            Some(ServiceTier::Priority),
        ))
    });
    cache
        .models
        .iter()
        .map(|row| (row.slug.clone(), row, None))
        .chain(fast)
        .collect()
}

fn add_alias(
    aliases: &mut BTreeMap<String, PublicModelId>,
    name: &str,
    id: PublicModelId,
) -> Result<(), ProxyError> {
    use std::collections::btree_map::Entry;
    match aliases.entry(name.to_owned()) {
        Entry::Vacant(entry) => {
            entry.insert(id);
        }
        Entry::Occupied(entry) if *entry.get() == id => (),
        Entry::Occupied(_) => {
            return Err(ProxyError::InvalidConfiguration("model_alias_collision"));
        }
    }
    Ok(())
}

fn claude_entries(
    entries: &mut Vec<ModelEntry>,
    profile: &CredentialProfileId,
    status: ModelAvailability,
    policy: &ProfileRoutingPolicy,
    explicit: Option<&BTreeSet<PublicModelId>>,
) -> Result<(), ProxyError> {
    let mut ids = BTreeMap::new();
    if let Some(explicit) = explicit {
        ids.extend(
            explicit
                .iter()
                .cloned()
                .map(|id| (id, ModelSource::Profile)),
        );
    } else {
        for &id in CLAUDE_MODELS {
            ids.insert(PublicModelId::new(id)?, ModelSource::BuiltIn);
        }
    }
    for target in policy
        .aliases
        .values()
        .filter(|id| id.provider() == ProviderId::Claude)
    {
        if explicit.is_some_and(|ids| !ids.contains(target)) {
            return Err(ProxyError::InvalidConfiguration(
                "claude_model_outside_allowlist",
            ));
        }
        ids.entry(target.clone()).or_insert(ModelSource::Profile);
    }
    entries.extend(ids.into_iter().map(|(id, source)| ModelEntry {
        upstream_id: id.to_string(),
        public_id: id,
        provider: ProviderId::Claude,
        credential_profile: profile.clone(),
        lane: ModelLane::Native,
        service_tier: None,
        capabilities: ModelCapabilities::default(),
        availability: status,
        source,
        freshness: Freshness::BuiltIn,
        visibility: ModelVisibility::Listed,
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn cache(slugs: &[&str]) -> PersistedModels {
        PersistedModels {
            client_id: "fixture".into(),
            sub_digest: "fixture".into(),
            registration_generation: "fixture".into(),
            models: slugs
                .iter()
                .map(|slug| CachedModel {
                    slug: (*slug).into(),
                    display_name: (*slug).into(),
                    supports_priority: None,
                })
                .collect(),
            observed_at: SystemTime::now(),
        }
    }

    #[test]
    fn configured_glm_aliases_can_share_an_unlisted_target() {
        let policy = ProfileRoutingPolicy {
            name: "fixture".parse().unwrap(),
            mode: crate::RoutingMode::Single(ProviderId::Glm),
            allowed: [ProviderId::Glm].into(),
            bindings: [(ProviderId::Glm, "fixture".parse().unwrap())].into(),
            aliases: ["next", "preview"]
                .into_iter()
                .map(|alias| (alias.into(), "glm:glm-9.9".parse().unwrap()))
                .collect(),
            reasoning: crate::ReasoningPortability::Off,
            images: crate::ImagePruning::Off,
        };
        let statuses = [(ProviderId::Glm, ModelAvailability::NeedsCredential)].into();
        let snapshot = build(&policy, &statuses, None, None).unwrap();
        let canonical = snapshot.resolve("glm:glm-9.9").unwrap();
        assert_eq!(canonical.availability, ModelAvailability::NeedsCredential);
        assert_eq!(canonical.source, ModelSource::Profile);
        assert_eq!(snapshot.resolve("next"), Ok(canonical));
        assert_eq!(snapshot.resolve("preview"), Ok(canonical));
        assert_eq!(
            snapshot.resolve_effective("glm-9.9"),
            Err(crate::ResolveError::UnknownModel)
        );
        assert_eq!(
            snapshot
                .resolve_effective("glm:glm-9.8")
                .unwrap()
                .capabilities,
            canonical.capabilities
        );
        let mut static_only = snapshot.clone();
        static_only.dynamic_models.clear();
        assert!(!snapshot.same_contents(&static_only));

        let mut invalid_policy = policy;
        invalid_policy
            .aliases
            .insert("invalid".into(), "glm:not-glm".parse().unwrap());
        assert!(matches!(
            build(&invalid_policy, &statuses, None, None),
            Err(ProxyError::InvalidConfiguration("unknown_alias_target"))
        ));
    }

    #[test]
    fn fast_variants_skip_models_with_explicitly_unsupported_priority() {
        let mut cache = cache(&["gpt-unknown", "gpt-unsupported", "gpt-supported"]);
        cache.models[1].supports_priority = Some(false);
        cache.models[2].supports_priority = Some(true);
        let rows: Vec<_> = openai_rows(&cache)
            .into_iter()
            .map(|(slug, _, _)| slug)
            .collect();
        assert_eq!(
            rows,
            [
                "gpt-unknown",
                "gpt-unsupported",
                "gpt-supported",
                "gpt-unknown-fast",
                "gpt-supported-fast"
            ]
        );
    }

    #[test]
    fn fast_variants_follow_server_rows_and_never_shadow_a_listed_slug() {
        let cache = cache(&["gpt-b", "gpt-a", "gpt-a-fast", &"x".repeat(128)]);
        let rows: Vec<_> = openai_rows(&cache)
            .into_iter()
            .map(|(slug, row, tier)| (slug, row.slug.clone(), tier))
            .collect();
        let long = "x".repeat(128);
        let fast = Some(ServiceTier::Priority);
        assert_eq!(
            rows,
            [
                ("gpt-b".into(), "gpt-b".into(), None),
                ("gpt-a".into(), "gpt-a".into(), None),
                ("gpt-a-fast".into(), "gpt-a-fast".into(), None),
                (long.clone(), long, None),
                ("gpt-b-fast".into(), "gpt-b".into(), fast),
            ]
        );
    }
}
