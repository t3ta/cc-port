use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    sync::Arc,
};

use ccport_proxy::{
    CatalogSnapshot, EffortCapabilities, Freshness, ModelAvailability, ModelSource,
    ModelVisibility, ProfileRoutingPolicy, ProviderId, ResolveOptions,
};
use serde_json::{Value, json};

use super::LocalRuntime;
use crate::{
    diagnostic::{Response, Result},
    launch::compat::resolve_model,
    profile::Slots,
};

pub(crate) struct Target<R> {
    pub(crate) runtime: R,
    pub(crate) policy: ProfileRoutingPolicy,
    pub(crate) slots: Slots,
}

impl<R: LocalRuntime> Target<R> {
    async fn catalog(&self, refresh: bool) -> Result<Arc<CatalogSnapshot>> {
        let options = ResolveOptions {
            routing: self.policy.clone(),
        };
        Ok(if refresh {
            self.runtime.refresh_catalog(&options).await?
        } else {
            self.runtime.catalog(&options).await?
        })
    }
}

pub(crate) async fn run(
    target: &Target<impl LocalRuntime>,
    additional_profiles: &[&str],
    refresh: bool,
    json_output: bool,
) -> Result<Response> {
    let snapshot = target.catalog(refresh).await?;
    let (document, mut text) = render(&snapshot, &target.policy, &target.slots, refresh);
    if !json_output && !additional_profiles.is_empty() {
        let _ = writeln!(
            text,
            "\nOther profiles with additional providers: {} (use --profile <name> or --all)",
            additional_profiles.join(", ")
        );
    }
    Ok(Response::display(json_output, document, text, 0))
}

pub(crate) async fn run_all(
    targets: &[Target<impl LocalRuntime>],
    refresh: bool,
    json_output: bool,
) -> Result<Response> {
    let mut refreshed_bindings = BTreeSet::new();
    let mut profiles = Vec::with_capacity(targets.len());
    let mut sections = Vec::with_capacity(targets.len());
    for target in targets {
        // The updated cache is shared by profiles that use the same OpenAI credential.
        let refresh_binding = refresh
            && target
                .policy
                .bindings
                .get(&ProviderId::OpenAi)
                .is_some_and(|id| refreshed_bindings.insert(id));
        let snapshot = target.catalog(refresh_binding).await?;
        let (document, text) = render(&snapshot, &target.policy, &target.slots, refresh);
        profiles.push(document);
        sections.push(text);
    }
    Ok(Response::display(
        json_output,
        json!({ "schema_version": 1, "all": true, "refresh_requested": refresh, "profiles": profiles }),
        sections.join("\n"),
        0,
    ))
}

fn render(
    snapshot: &CatalogSnapshot,
    policy: &ProfileRoutingPolicy,
    slots: &Slots,
    refresh: bool,
) -> (Value, String) {
    let mut text = format!("Profile: {} (local model catalog)\n", policy.name.as_str());
    let models: Vec<_> = snapshot.entries().iter().filter(|entry| entry.visibility == ModelVisibility::Listed).map(|entry| {
        let availability = match entry.availability {
            ModelAvailability::Ready => "ready",
            ModelAvailability::NeedsCredential => "needs_credential",
            ModelAvailability::PlanNotVerified => "plan_not_verified",
            ModelAvailability::Unavailable => "unavailable",
            _ => "unknown",
        };
        let src = match entry.source {
            ModelSource::BuiltIn => "built_in", ModelSource::Profile => "profile", ModelSource::OpenAiCache => "openai_cache",
            ModelSource::GlmCapabilityTable => "glm_capability_table", _ => "unknown",
        };
        let (freshness, age_secs) = match entry.freshness {
            Freshness::BuiltIn => ("built_in", None), Freshness::Fresh { age } => ("fresh", Some(age.as_secs())),
            Freshness::Stale { age } => ("stale", Some(age.as_secs())), _ => ("unknown", None),
        };
        let effort = match &entry.capabilities.effort {
            EffortCapabilities::Unsupported => json!({"kind": "unsupported"}),
            EffortCapabilities::Levels { default, supported } => json!({"kind": "levels", "default": default.as_ref().map(|id| id.as_str()), "supported": supported.iter().map(|lvl| lvl.id.as_str()).collect::<Vec<_>>()}),
            _ => json!({"kind": "unknown"}),
        };
        let display_name = snapshot.display_name(&entry.public_id);
        // Keep each model on one terminal line even if the remote label contains control characters.
        let name = display_name.map(|name| name.replace(char::is_control, " "));
        let suffix = name.as_ref().map_or_else(String::new, |name| format!("\t{name}"));
        let _ = writeln!(text, "{}\t{}\t{availability}\t{freshness}{suffix}", entry.public_id, entry.provider.as_str());
        let mut model = json!({ "id": entry.public_id.as_str(), "provider": entry.provider.as_str(), "availability": availability, "source": src, "freshness": freshness, "age_secs": age_secs,
            "capabilities": { "max_context_tokens": entry.capabilities.max_context_tokens, "max_input_tokens": entry.capabilities.max_input_tokens, "max_output_tokens": entry.capabilities.max_output_tokens, "auto_compact_window": entry.capabilities.auto_compact_window, "effort": effort }
        });
        if let Some(name) = name {
            model["display_name"] = json!(name);
        }
        model
    }).collect();
    let stale = snapshot.entries().iter().any(|entry| {
        entry.visibility == ModelVisibility::Listed
            && matches!(entry.freshness, Freshness::Stale { .. })
    });
    let warning = stale.then_some(if refresh {
        "Showing stale local data because the current model catalog could not be fetched"
    } else {
        "The local model catalog is stale. Run ccport models --refresh if you need fresh data"
    });
    if let Some(warning) = warning {
        let _ = writeln!(text, "Warning: {warning}");
    }
    let slot_rows = render_slots(&mut text, snapshot, policy, slots);
    let aliases = render_aliases(&mut text, snapshot, policy);
    (
        json!({ "schema_version": 1, "profile": policy.name.as_str(), "generation": snapshot.generation(), "refresh_requested": refresh, "stale":stale, "stale_reason":warning, "models": models, "slots": slot_rows, "aliases": aliases }),
        text,
    )
}

fn render_slots(
    text: &mut String,
    snapshot: &CatalogSnapshot,
    policy: &ProfileRoutingPolicy,
    slots: &Slots,
) -> BTreeMap<&'static str, Value> {
    let _ = writeln!(text, "\nSlots:");
    slots
        .assignments()
        .into_iter()
        .map(|slot| {
            let entry = resolve_model(policy, snapshot, slot.effective).ok();
            let resolved = entry.as_deref().map(|entry| entry.public_id.as_str());
            let _ = write!(text, "  {}\t", slot.name);
            if let Some(configured) = slot.configured {
                let _ = write!(text, "{configured}");
            } else if let Some(source) = slot.inherited_from {
                let _ = write!(text, "(from {source})");
            }
            let _ = writeln!(text, " -> {}", resolved.unwrap_or("(unresolved)"));
            (
                slot.name,
                json!({ "configured": slot.configured, "effective": slot.effective, "resolved": resolved }),
            )
        })
        .collect()
}

fn render_aliases(
    text: &mut String,
    snapshot: &CatalogSnapshot,
    policy: &ProfileRoutingPolicy,
) -> Vec<Value> {
    let mut aliases: BTreeMap<_, _> = snapshot
        .aliases()
        .filter(|&(alias, entry)| {
            entry.provider != ProviderId::Glm
                || alias != entry.upstream_id
                || policy.aliases.contains_key(alias)
        })
        .map(|(alias, entry)| (alias, Some(entry)))
        .collect();
    for alias in policy.aliases.keys() {
        aliases
            .entry(alias.as_str())
            .or_insert_with(|| snapshot.resolve(alias).ok());
    }
    let auto = policy
        .allowed
        .contains(&ProviderId::OpenAi)
        .then(|| resolve_model(policy, snapshot, "auto").ok());
    if let Some(entry) = &auto {
        aliases.insert("auto", entry.as_deref());
    }
    if !aliases.is_empty() {
        let _ = writeln!(text, "\nAliases:");
    }
    aliases
        .into_iter()
        .map(|(alias, entry)| {
            let target = entry.map(|entry| entry.public_id.as_str());
            let provider = entry.map(|entry| entry.provider.as_str());
            let _ = writeln!(text, "  {alias}\t-> {}", target.unwrap_or("(unresolved)"));
            json!({ "alias": alias, "target": target, "provider": provider })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use ccport_proxy::{CredentialProfileId, CredentialState};

    use super::*;
    use crate::{commands::fixture::Fake, config, diagnostic::Output};

    #[tokio::test]
    async fn refreshes_once_per_openai_binding_without_reusing_profile_views() {
        let temp = tempfile::tempdir().unwrap();
        let config = config::load(&temp.path().join("config.toml"))
            .unwrap()
            .config;
        let target = |profile: &str| {
            let selected = config.get(profile).unwrap();
            Target {
                runtime: Fake {
                    credential: CredentialState::Usable,
                    fail: false,
                },
                policy: selected.policy(profile).unwrap(),
                slots: selected.slots().clone(),
            }
        };
        let mut targets = [target("mixed"), target("openai"), target("openai")];
        targets[2].policy.bindings.insert(
            ProviderId::OpenAi,
            CredentialProfileId::new("other").unwrap(),
        );

        for (refresh, generations) in [(false, [11, 11, 11]), (true, [12, 11, 12])] {
            let response = run_all(&targets, refresh, true).await.unwrap();
            let Output::Json(document) = response.output else {
                panic!("expected JSON output");
            };
            assert_eq!(document["refresh_requested"], refresh);
            let profiles = document["profiles"].as_array().unwrap();
            assert_eq!(profiles.len(), 3);
            for (profile, generation) in profiles.iter().zip(generations) {
                assert_eq!(profile["refresh_requested"], refresh);
                assert_eq!(profile["generation"], generation);
            }
            assert_eq!(profiles[0]["slots"]["main"]["effective"], "@glm/main");
            assert_eq!(profiles[1]["slots"]["main"]["effective"], "auto");
            assert_eq!(
                profiles[1]["slots"]["main"]["resolved"],
                "openai:gpt-fixture"
            );
        }
    }
}
