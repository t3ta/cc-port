#[path = "catalog/sources.rs"]
pub(crate) mod sources;
#[path = "catalog/wire.rs"]
pub(crate) mod wire;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
    time::Duration,
};

use thiserror::Error;

use crate::{
    CredentialProfileId, EffortId, ProfileRoutingPolicy, ProviderId, ProxyError, PublicModelId,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ModelLane {
    Native,
    OpenAiResponses,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ServiceTier {
    Standard,
    Priority,
    Ultrafast,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CapabilitySupport {
    #[default]
    Unknown,
    Unsupported,
    Supported,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MediaCapabilities {
    pub images: CapabilitySupport,
    pub documents: CapabilitySupport,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffortLevel {
    pub id: EffortId,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum EffortCapabilities {
    #[default]
    Unknown,
    Unsupported,
    Levels {
        default: Option<EffortId>,
        supported: Vec<EffortLevel>,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelCapabilities {
    pub effort: EffortCapabilities,
    pub max_context_tokens: Option<NonZeroU32>,
    pub max_input_tokens: Option<NonZeroU32>,
    pub max_output_tokens: Option<NonZeroU32>,
    pub auto_compact_window: Option<NonZeroU32>,
    pub media: MediaCapabilities,
    pub native_count_tokens: CapabilitySupport,
    pub artifact_tools: CapabilitySupport,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ModelAvailability {
    Ready,
    NeedsCredential,
    PlanNotVerified,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ModelSource {
    BuiltIn,
    Profile,
    OpenAiCache,
    GlmCapabilityTable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Freshness {
    BuiltIn,
    Fresh { age: Duration },
    Stale { age: Duration },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelVisibility {
    Listed,
    Hidden,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelEntry {
    pub public_id: PublicModelId,
    pub provider: ProviderId,
    pub upstream_id: String,
    pub credential_profile: CredentialProfileId,
    pub lane: ModelLane,
    pub service_tier: Option<ServiceTier>,
    pub capabilities: ModelCapabilities,
    pub availability: ModelAvailability,
    pub source: ModelSource,
    pub freshness: Freshness,
    pub visibility: ModelVisibility,
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ResolveError {
    #[error("The requested model is not available in the catalog.")]
    UnknownModel,
    #[error("The requested model is not allowed by the profile.")]
    ProviderNotAllowed,
}

pub trait ModelResolver {
    fn generation(&self) -> u64;
    fn entries(&self) -> &[ModelEntry];
    fn resolve(&self, requested: &str) -> Result<&ModelEntry, ResolveError>;
}

#[derive(Clone, Eq, PartialEq)]
struct DynamicModelBinding {
    credential_profile: CredentialProfileId,
    availability: ModelAvailability,
}

impl DynamicModelBinding {
    fn entry(&self, id: PublicModelId) -> Option<ModelEntry> {
        let provider = id.provider();
        let (upstream_id, capabilities) = match provider {
            ProviderId::Claude => (id.as_str(), ModelCapabilities::default()),
            ProviderId::Glm => {
                let slug = id.as_str().strip_prefix("glm:")?;
                // The high-speed model must come from the opt-in capability table.
                if !slug.starts_with("glm-")
                    || slug.eq_ignore_ascii_case(crate::providers::glm::HIGHSPEED_MODEL)
                {
                    return None;
                }
                (
                    slug,
                    ModelCapabilities {
                        media: MediaCapabilities {
                            documents: CapabilitySupport::Unsupported,
                            ..MediaCapabilities::default()
                        },
                        native_count_tokens: CapabilitySupport::Unsupported,
                        artifact_tools: CapabilitySupport::Unsupported,
                        ..ModelCapabilities::default()
                    },
                )
            }
            ProviderId::OpenAi => return None,
        };
        Some(ModelEntry {
            upstream_id: upstream_id.to_owned(),
            public_id: id,
            provider,
            credential_profile: self.credential_profile.clone(),
            lane: ModelLane::Native,
            service_tier: None,
            capabilities,
            availability: self.availability,
            source: ModelSource::Profile,
            freshness: Freshness::BuiltIn,
            visibility: ModelVisibility::Listed,
        })
    }
}

#[derive(Clone)]
pub struct CatalogSnapshot {
    generation: u64,
    openai_binding: Option<crate::OpenAiRegistrationBinding>,
    display_names: BTreeMap<PublicModelId, String>,
    entries: Vec<ModelEntry>,
    routes: BTreeMap<String, usize>,
    dynamic_models: BTreeMap<ProviderId, DynamicModelBinding>,
}

impl std::fmt::Debug for CatalogSnapshot {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("CatalogSnapshot")
            .field("generation", &self.generation)
            .field("entries", &self.entries)
            .finish_non_exhaustive()
    }
}

impl CatalogSnapshot {
    /// Builds just the static and dynamic-native routes, without loading credentials or the OpenAI cache.
    /// This snapshot is for configuration validation, not for checking provider availability.
    pub fn for_profile_validation(
        policy: &ProfileRoutingPolicy,
        claude_models: Option<&BTreeSet<PublicModelId>>,
    ) -> Result<Self, ProxyError> {
        policy.validate()?;
        if claude_models.is_some_and(|models| models.len() > crate::ProxyRuntime::MAX_CLAUDE_MODELS)
        {
            return Err(ProxyError::InvalidConfiguration("invalid_claude_models"));
        }
        let statuses = policy
            .bindings
            .keys()
            .map(|&provider| (provider, ModelAvailability::PlanNotVerified))
            .collect();
        sources::build(policy, &statuses, claude_models, None)
    }

    /// Pure constructor with no dynamic model fallback.
    pub fn new(
        generation: u64,
        mut entries: Vec<ModelEntry>,
        aliases: BTreeMap<String, PublicModelId>,
    ) -> Result<Self, ProxyError> {
        // Stable sort: OpenAI models arrive in server preference order.
        entries.sort_by(|a, b| match a.provider.cmp(&b.provider) {
            std::cmp::Ordering::Equal if a.provider != ProviderId::OpenAi => {
                a.public_id.cmp(&b.public_id)
            }
            order => order,
        });
        let mut positions = BTreeMap::new();
        let mut routes = BTreeMap::new();
        for (index, entry) in entries.iter().enumerate() {
            if entry.public_id.provider() != entry.provider {
                return Err(ProxyError::InvalidConfiguration("model_provider_mismatch"));
            }
            if !crate::ids::model_slug(&entry.upstream_id) {
                return Err(ProxyError::InvalidConfiguration(
                    "invalid_upstream_model_id",
                ));
            }
            if entry.provider == ProviderId::Claude && entry.upstream_id != entry.public_id.as_str()
            {
                return Err(ProxyError::InvalidConfiguration("claude_model_rewrite"));
            }
            if positions.insert(&entry.public_id, index).is_some() {
                return Err(ProxyError::InvalidConfiguration("duplicate_model"));
            }
            if entry.visibility == ModelVisibility::Listed {
                routes.insert(entry.public_id.to_string(), index);
            }
        }
        for (alias, target) in aliases {
            crate::routing::validate_alias(&alias, &target)?;
            let index = positions
                .get(&target)
                .ok_or(ProxyError::InvalidConfiguration("unknown_alias_target"))?;
            if entries[*index].visibility == ModelVisibility::Hidden {
                return Err(ProxyError::InvalidConfiguration("hidden_model_alias"));
            }
            if routes.insert(alias, *index).is_some() {
                return Err(ProxyError::InvalidConfiguration("model_alias_collision"));
            }
        }
        for (role, candidates) in [
            ("@glm/main", ["glm:glm-5.4", "glm:glm-5.3"]),
            ("@glm/subagent", ["glm:glm-5.3", "glm:glm-5.4"]),
            ("@glm/small", ["glm:glm-5-turbo", "glm:glm-4.7"]),
        ] {
            if let Some(index) = candidates
                .iter()
                .find_map(|candidate| routes.get(*candidate).copied())
            {
                routes.insert(role.to_owned(), index);
            }
        }
        for (role, alias, family) in [
            ("@claude/main", "opus", "opus"),
            ("@claude/default", "opus", "opus"),
            ("@claude/subagent", "sonnet", "sonnet"),
            ("@claude/small", "haiku", "haiku"),
            ("@claude/fable", "fable", "fable"),
        ] {
            let prefix = format!("claude-{family}-");
            let index = entries.iter().rposition(|entry| {
                entry.provider == ProviderId::Claude
                    && entry.visibility == ModelVisibility::Listed
                    && entry.upstream_id.starts_with(&prefix)
            });
            if let Some(index) = index {
                routes.insert(role.to_owned(), index);
                routes.entry(alias.to_owned()).or_insert(index);
            }
        }
        Ok(Self {
            generation,
            openai_binding: None,
            display_names: BTreeMap::new(),
            entries,
            routes,
            dynamic_models: BTreeMap::new(),
        })
    }

    pub(crate) fn same_contents(&self, other: &Self) -> bool {
        self.openai_binding == other.openai_binding
            && self.dynamic_models == other.dynamic_models
            && self.display_names == other.display_names
            && self.routes == other.routes
            && self.entries.len() == other.entries.len()
            && self.entries.iter().zip(&other.entries).all(|(old, new)| {
                if old == new {
                    return true;
                }
                // An age increase alone does not change the routing generation.
                std::mem::discriminant(&old.freshness) == std::mem::discriminant(&new.freshness)
                    && {
                        let mut entry = old.clone();
                        entry.freshness = new.freshness;
                        entry == *new
                    }
            })
    }

    pub(crate) fn set_openai_models(
        &mut self,
        binding: crate::OpenAiRegistrationBinding,
        display_names: BTreeMap<PublicModelId, String>,
    ) {
        self.openai_binding = Some(binding);
        self.display_names = display_names;
    }

    pub(crate) fn openai_binding(&self) -> Option<&crate::OpenAiRegistrationBinding> {
        self.openai_binding.as_ref()
    }

    pub fn display_name(&self, id: &PublicModelId) -> Option<&str> {
        self.display_names.get(id).map(String::as_str)
    }

    pub(crate) fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn entries(&self) -> &[ModelEntry] {
        &self.entries
    }

    /// Non-canonical routes and their targets, ordered by alias.
    pub fn aliases(&self) -> impl Iterator<Item = (&str, &ModelEntry)> {
        self.routes.iter().filter_map(|(alias, &index)| {
            let entry = &self.entries[index];
            (alias != entry.public_id.as_str()).then_some((alias.as_str(), entry))
        })
    }

    pub fn resolve(&self, requested: &str) -> Result<&ModelEntry, ResolveError> {
        self.routes
            .get(requested)
            .map(|&index| &self.entries[index])
            .ok_or(ResolveError::UnknownModel)
    }

    /// Resolve a catalog route or pass through a canonical ID allowed by this profile.
    /// Entries produced on demand do not become part of the catalog.
    pub fn resolve_effective(&self, requested: &str) -> Result<Cow<'_, ModelEntry>, ResolveError> {
        if let Ok(entry) = self.resolve(requested) {
            return Ok(Cow::Borrowed(entry));
        }
        let id = PublicModelId::new(requested).map_err(|_| ResolveError::UnknownModel)?;
        let binding = self
            .dynamic_models
            .get(&id.provider())
            .ok_or(ResolveError::UnknownModel)?;
        if self.entries.iter().any(|entry| entry.public_id == id) {
            return Err(ResolveError::UnknownModel);
        }
        binding
            .entry(id)
            .map(Cow::Owned)
            .ok_or(ResolveError::UnknownModel)
    }
}

impl ModelResolver for CatalogSnapshot {
    fn generation(&self) -> u64 {
        self.generation()
    }

    fn entries(&self) -> &[ModelEntry] {
        self.entries()
    }

    fn resolve(&self, requested: &str) -> Result<&ModelEntry, ResolveError> {
        self.resolve(requested)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_follow_route_order_and_exclude_canonical_ids() {
        let entries = crate::providers::glm::catalog_entries(
            &CredentialProfileId::new("fixture").unwrap(),
            ModelAvailability::Ready,
            false,
        )
        .unwrap();
        let snapshot = CatalogSnapshot::new(
            1,
            entries,
            BTreeMap::from([
                ("zeta".into(), "glm:glm-5.4".parse().unwrap()),
                ("alpha".into(), "glm:glm-5.3".parse().unwrap()),
            ]),
        )
        .unwrap();
        let aliases: Vec<_> = snapshot
            .aliases()
            .map(|(alias, entry)| {
                assert!(std::ptr::eq(entry, snapshot.resolve(alias).unwrap()));
                (alias, entry.public_id.as_str())
            })
            .collect();
        assert_eq!(
            aliases,
            [
                ("@glm/main", "glm:glm-5.4"),
                ("@glm/small", "glm:glm-5-turbo"),
                ("@glm/subagent", "glm:glm-5.3"),
                ("alpha", "glm:glm-5.3"),
                ("zeta", "glm:glm-5.4"),
            ]
        );
        assert!(snapshot.resolve("glm:glm-5.4").is_ok());
    }
}
