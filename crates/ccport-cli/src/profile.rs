use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use ccport_proxy::{
    CatalogSnapshot, CredentialBinding, CredentialProfileId, CredentialSource, ImagePruning,
    OwnedBackend, ProfileName, ProfileRoutingPolicy, ProviderId, ProxyRuntime, PublicModelId,
    ReasoningPortability, RoutingMode, RuntimeConfig, SecretString, StatePaths,
};
use serde::{Deserialize, Serialize};

use crate::{
    config::{self, Config},
    diagnostic::{CliError, Result},
    dispatch::{Launch, RESERVED},
    platform::{Environment, Paths},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ConfigMode {
    #[default]
    Isolated,
    Ephemeral,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum LaunchMode {
    #[default]
    Proxy,
    Direct,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Source {
    Auto,
    Keychain,
    File,
    Env,
    Siwc,
    Opencode,
    ClaudeCli,
}

impl Source {
    pub(crate) fn compatible(self, provider: ProviderId) -> bool {
        match self {
            Self::Auto | Self::Keychain | Self::File => provider == ProviderId::Glm,
            Self::Env | Self::Opencode => provider == ProviderId::Glm,
            Self::Siwc => provider == ProviderId::OpenAi,
            Self::ClaudeCli => provider == ProviderId::Claude,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Credential {
    provider: String,
    source: Source,
    auth_file: Option<PathBuf>,
    env_var: Option<String>,
}

impl Credential {
    pub(crate) fn validate(&self) -> Result<()> {
        let provider = parse_provider(&self.provider)?;
        if !self.source.compatible(provider)
            || (self.auth_file.is_some() && !matches!(self.source, Source::Opencode))
            || self
                .auth_file
                .as_ref()
                .is_some_and(|path| path.as_os_str().is_empty())
            || (self.env_var.is_some() && self.source != Source::Env)
            || self
                .env_var
                .as_deref()
                .is_some_and(|name| !valid_glm_env(name))
        {
            return Err(CliError::invalid(
                "invalid_credential_source",
                "The credential method does not match the provider",
            ));
        }
        Ok(())
    }

    fn binding(
        &self,
        id: CredentialProfileId,
        provider: ProviderId,
        override_source: Option<Source>,
        paths: &Paths,
        env: &Environment,
    ) -> Result<CredentialBinding> {
        let source = override_source.unwrap_or(self.source);
        if !source.compatible(provider) {
            return Err(CliError::invalid(
                "invalid_credential_source",
                "This credential source is not supported by the selected provider",
            ));
        }
        let auth_file = |default: PathBuf| {
            self.auth_file
                .as_ref()
                .filter(|_| source == self.source)
                .map_or(default, |p| config::file_path(p, &paths.home, &paths.cwd))
        };
        let resolved = match source {
            // Unsigned rebuilds can trigger repeated Keychain prompts.
            // Use the file store by default on every OS and require explicit Keychain selection.
            Source::Auto | Source::File => CredentialSource::Owned {
                backend: OwnedBackend::File,
            },
            Source::Keychain => CredentialSource::Owned {
                backend: OwnedBackend::Keychain,
            },
            Source::Env => {
                let name = self
                    .env_var
                    .as_deref()
                    .filter(|_| source == self.source)
                    .unwrap_or("CCPORT_GLM_API_KEY");
                let key = env.text(name)?.filter(|key| !key.is_empty());
                if key.is_some_and(|key| {
                    key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic())
                }) {
                    return Err(CliError::invalid(
                        "invalid_glm_bearer",
                        "Invalid GLM credential format",
                    ));
                }
                CredentialSource::EphemeralGlm {
                    key: key.map(|key| SecretString::from(key.to_owned())),
                }
            }
            Source::Siwc => CredentialSource::Owned {
                backend: OwnedBackend::File,
            },
            Source::Opencode => {
                let data = env
                    .get("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .unwrap_or_else(|| paths.home.join(".local/share"));
                CredentialSource::OpenCodeGlmReadOnly {
                    auth_file: auth_file(data.join("opencode/auth.json")),
                }
            }
            Source::ClaudeCli => CredentialSource::ClaudeClient,
        };
        Ok(CredentialBinding {
            profile: id,
            provider,
            source: resolved,
        })
    }
}

pub(crate) fn valid_glm_env(name: &str) -> bool {
    name == "ZAI_API_KEY"
        || (name
            .strip_prefix("CCPORT_GLM_")
            .is_some_and(|rest| !rest.is_empty())
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Slots {
    pub(crate) main: String,
    pub(crate) subagent: String,
    pub(crate) small: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fable: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) opus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sonnet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) haiku: Option<String>,
}

pub(crate) struct SlotAssignment<'a> {
    pub(crate) name: &'static str,
    pub(crate) configured: Option<&'a str>,
    pub(crate) effective: &'a str,
    pub(crate) inherited_from: Option<&'static str>,
}

impl Slots {
    pub(crate) fn configured(&self) -> [(&'static str, Option<&str>); 7] {
        let [fable, opus, sonnet, haiku] = self.named();
        [
            ("main", Some(&self.main)),
            ("subagent", Some(&self.subagent)),
            ("small", Some(&self.small)),
            fable,
            opus,
            sonnet,
            haiku,
        ]
    }

    pub(crate) fn assignments(&self) -> [SlotAssignment<'_>; 7] {
        self.configured().map(|(name, configured)| {
            let inherited = match (name, configured) {
                ("subagent", Some("inherit")) | ("fable" | "opus", None) => {
                    Some(("main", self.main.as_str()))
                }
                ("sonnet", None) if self.subagent == "inherit" => {
                    Some(("main", self.main.as_str()))
                }
                ("sonnet", None) => Some(("subagent", self.subagent.as_str())),
                ("haiku", None) => Some(("small", self.small.as_str())),
                _ => None,
            };
            SlotAssignment {
                name,
                configured,
                effective: inherited
                    .map(|(_, model)| model)
                    .or(configured)
                    .expect("optional slots have fallbacks"),
                inherited_from: inherited.map(|(slot, _)| slot),
            }
        })
    }

    fn named(&self) -> [(&'static str, Option<&str>); 4] {
        [
            ("fable", self.fable.as_deref()),
            ("opus", self.opus.as_deref()),
            ("sonnet", self.sonnet.as_deref()),
            ("haiku", self.haiku.as_deref()),
        ]
    }

    fn apply_named_env(&mut self, env: &Environment) -> Result<()> {
        for (key, slot) in [
            ("CCPORT_DEFAULT_FABLE_MODEL", &mut self.fable),
            ("CCPORT_DEFAULT_OPUS_MODEL", &mut self.opus),
            ("CCPORT_DEFAULT_SONNET_MODEL", &mut self.sonnet),
            ("CCPORT_DEFAULT_HAIKU_MODEL", &mut self.haiku),
        ] {
            if let Some(value) = env.text(key)? {
                *slot = Some(value.to_owned());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum ModelSetting {
    #[value(name = "slots.main")]
    Main,
    #[value(name = "slots.subagent")]
    Subagent,
    #[value(name = "slots.small")]
    Small,
    #[value(name = "slots.fable")]
    Fable,
    #[value(name = "slots.opus")]
    Opus,
    #[value(name = "slots.sonnet")]
    Sonnet,
    #[value(name = "slots.haiku")]
    Haiku,
    #[value(name = "claude_models")]
    ClaudeModels,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum AutoCompact {
    ClaudeOnly,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    providers: Vec<String>,
    #[serde(default)]
    launch_mode: LaunchMode,
    #[serde(default)]
    config_mode: ConfigMode,
    credentials: BTreeMap<String, String>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
    claude_models: Option<Vec<String>>,
    auto_compact: Option<AutoCompact>,
    slots: Slots,
    #[serde(default)]
    allow_cross_provider: bool,
    #[serde(default)]
    carry_portable_summary: bool,
}

fn parse_provider(value: &str) -> Result<ProviderId> {
    value.parse().map_err(|_| {
        CliError::invalid(
            "invalid_provider",
            "Provider must be openai, glm, or claude",
        )
    })
}

impl Profile {
    pub(crate) fn is_mixed(&self) -> bool {
        self.providers.len() > 1
    }

    pub(crate) fn slots(&self) -> &Slots {
        &self.slots
    }

    pub(crate) fn set_models(&mut self, key: ModelSetting, models: Vec<String>) -> Result<()> {
        if matches!(key, ModelSetting::ClaudeModels) {
            self.claude_models = Some(models);
            return Ok(());
        }
        let [model]: [String; 1] = models.try_into().map_err(|_| {
            CliError::invalid("invalid_arguments", "A model slot takes exactly one model")
        })?;
        match key {
            ModelSetting::Main => self.slots.main = model,
            ModelSetting::Subagent => self.slots.subagent = model,
            ModelSetting::Small => self.slots.small = model,
            ModelSetting::Fable => self.slots.fable = Some(model),
            ModelSetting::Opus => self.slots.opus = Some(model),
            ModelSetting::Sonnet => self.slots.sonnet = Some(model),
            ModelSetting::Haiku => self.slots.haiku = Some(model),
            ModelSetting::ClaudeModels => unreachable!(),
        }
        Ok(())
    }

    pub(crate) fn validate_model_references(&self, name: &str) -> Result<()> {
        let policy = self.policy(name)?;
        let claude_models = self.claude_model_ids()?;
        let catalog = CatalogSnapshot::for_profile_validation(&policy, claude_models.as_ref())?;
        for slot in self.slots.assignments() {
            let value = slot.effective;
            // OpenAI routes require a cache at launch; configuration edits never read it.
            let openai_deferred = policy.allowed.contains(&ProviderId::OpenAi)
                && (value == "auto"
                    || policy
                        .aliases
                        .get(value)
                        .is_some_and(|id| id.provider() == ProviderId::OpenAi)
                    || (value.starts_with("openai:") && PublicModelId::new(value).is_ok()));
            if !openai_deferred && catalog.resolve_effective(value).is_err() {
                return Err(CliError::invalid(
                    "invalid_model_slot",
                    "The model slot cannot be resolved for this profile and its allowlist",
                )
                .with_safe_detail(slot.name));
            }
        }
        Ok(())
    }

    pub(crate) fn has_providers_not_in(&self, other: &Self) -> bool {
        self.providers
            .iter()
            .any(|id| !other.providers.contains(id))
    }

    pub(crate) fn catalog_slots(&self, env: &Environment) -> Result<Slots> {
        let slots = self.effective_slots(env, None)?;
        // An OpenAI override can be inspected as unresolved on a non-OpenAI profile.
        validate_slots(&slots, true)?;
        Ok(slots)
    }

    fn effective_slots(&self, env: &Environment, main_override: Option<&str>) -> Result<Slots> {
        let mut slots = self.slots.clone();
        if let Some(value) = main_override {
            slots.main = value.to_owned();
        } else if let Some(value) = env.text("CCPORT_MODEL")? {
            slots.main = value.to_owned();
        }
        if let Some(value) = env.text("CCPORT_SMALL_MODEL")? {
            slots.small = value.to_owned();
        }
        if let Some(value) = env.text("CCPORT_SUBAGENT_MODEL")? {
            slots.subagent = value.to_owned();
        }
        slots.apply_named_env(env)?;
        Ok(slots)
    }

    pub(crate) fn validate(&self, credentials: &BTreeMap<String, Credential>) -> Result<()> {
        let providers: BTreeSet<_> = self
            .providers
            .iter()
            .map(|p| parse_provider(p))
            .collect::<Result<_>>()?;
        if providers.is_empty()
            || providers.len() != self.providers.len()
            || self.credentials.len() != providers.len()
        {
            return Err(CliError::invalid(
                "invalid_provider_bindings",
                "List each provider only once and supply a credential binding for each",
            ));
        }
        if self.allow_cross_provider != self.is_mixed()
            || (self.is_mixed() && self.config_mode != ConfigMode::Isolated)
            || (self.carry_portable_summary && !self.is_mixed())
        {
            return Err(CliError::invalid(
                "invalid_mixed_profile",
                "Mixed profiles require allow_cross_provider = true and isolated mode",
            ));
        }
        if self.launch_mode == LaunchMode::Direct && providers != BTreeSet::from([ProviderId::Glm])
        {
            return Err(CliError::invalid(
                "direct_requires_glm_only",
                "Direct mode is available only for single-provider GLM profiles",
            ));
        }
        for p in &providers {
            let valid = self
                .credentials
                .get(p.as_str())
                .and_then(|id| credentials.get(id))
                .is_some_and(|binding| binding.provider == p.as_str());
            if !valid {
                return Err(CliError::invalid(
                    "invalid_credential_binding",
                    "The credential binding must match the provider",
                ));
            }
        }
        if self.auto_compact.is_some()
            && (!self.is_mixed() || !providers.contains(&ProviderId::Claude))
        {
            return Err(CliError::invalid(
                "invalid_auto_compact_profile",
                "auto_compact = 'claude-only' requires a mixed profile that includes Claude",
            ));
        }
        if self.claude_models.is_some() {
            if !providers.contains(&ProviderId::Claude) {
                return Err(invalid_claude_models());
            }
            self.claude_model_ids()?;
        }
        validate_slots(&self.slots, self.providers.iter().any(|id| id == "openai"))?;
        Ok(())
    }

    fn claude_model_ids(&self) -> Result<Option<BTreeSet<PublicModelId>>> {
        self.claude_models
            .as_ref()
            .map(|values| {
                let ids: BTreeSet<_> = values
                    .iter()
                    .map(PublicModelId::new)
                    .collect::<std::result::Result<_, _>>()?;
                if ids.is_empty()
                    || ids.len() != values.len()
                    || ids.iter().any(|id| id.provider() != ProviderId::Claude)
                {
                    return Err(invalid_claude_models());
                }
                Ok(ids)
            })
            .transpose()
    }

    pub(crate) fn configure_runtime(&self, runtime: ProxyRuntime) -> Result<ProxyRuntime> {
        if let Some(ids) = self.claude_model_ids()? {
            Ok(runtime.with_claude_models(ids)?)
        } else {
            Ok(runtime)
        }
    }

    pub(crate) fn launch_mode(&self) -> LaunchMode {
        self.launch_mode
    }

    pub(crate) fn isolated_claude_sign_in_hint(&self, name: &str) -> Option<String> {
        (self.config_mode == ConfigMode::Isolated).then(|| {
            format!(
                "If you are not signed in, run 'ccport launch --profile {name} --config-mode isolated', complete any launch setup, then sign in inside that Claude Code session."
            )
        })
    }

    pub(crate) fn require_writable_auth(
        &self,
        config: &Config,
        provider: ProviderId,
        override_source: Option<Source>,
        sign_in_hint: Option<&str>,
    ) -> Result<()> {
        let binding = self
            .credentials
            .get(provider.as_str())
            .and_then(|id| config.credentials.get(id))
            .ok_or_else(|| {
                CliError::invalid(
                    "provider_not_in_profile",
                    "The requested provider is not part of this profile",
                )
            })?;
        let source = override_source.unwrap_or(binding.source);
        if !source.compatible(provider) {
            return Err(CliError::invalid(
                "invalid_credential_source",
                "This credential source is not supported by the selected provider",
            ));
        }
        let detail = match source {
            Source::Auto | Source::Keychain | Source::File | Source::Siwc => return Ok(()),
            Source::Opencode => {
                "OpenCode credentials are read-only. Manage authentication in OpenCode"
            }
            Source::Env => "Credentials from environment variables cannot be changed here",
            Source::ClaudeCli => "Manage Claude Code authentication in Claude Code",
        };
        let error = CliError::invalid("credential_source_read_only", detail);
        Err(match (source, sign_in_hint) {
            (Source::ClaudeCli, Some(hint)) => error.with_safe_detail(hint),
            _ => error,
        })
    }

    pub(crate) fn policy(&self, name: &str) -> Result<ProfileRoutingPolicy> {
        let allowed: BTreeSet<_> = self
            .providers
            .iter()
            .map(|p| parse_provider(p))
            .collect::<Result<_>>()?;
        let mode = if self.is_mixed() {
            RoutingMode::Mixed
        } else {
            RoutingMode::Single(*allowed.first().ok_or_else(|| {
                CliError::invalid("invalid_provider_bindings", "No provider was specified")
            })?)
        };
        let bindings = self
            .credentials
            .iter()
            .map(|(p, id)| Ok((parse_provider(p)?, CredentialProfileId::new(id)?)))
            .collect::<Result<_>>()?;
        Ok(ProfileRoutingPolicy {
            name: ProfileName::new(name)?,
            mode,
            allowed,
            bindings,
            aliases: self
                .aliases
                .iter()
                .map(|(alias, id)| Ok((alias.clone(), PublicModelId::new(id)?)))
                .collect::<Result<_>>()?,
            reasoning: if self.carry_portable_summary {
                ReasoningPortability::VerifiedProviderSummary
            } else {
                ReasoningPortability::Off
            },
            images: ImagePruning::Off,
        })
    }
}

fn invalid_claude_models() -> CliError {
    CliError::invalid(
        "invalid_claude_models",
        "claude_models requires a profile that includes Claude and a list of unique canonical model IDs",
    )
}

pub(crate) fn validate_name(name: &str) -> Result<()> {
    let valid = (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && !RESERVED.contains(&name);
    if valid {
        Ok(())
    } else {
        Err(CliError::invalid(
            "invalid_profile_name",
            "Profile names must start with a lowercase ASCII letter and contain only lowercase ASCII letters, digits, hyphens, or underscores. Reserved names are not allowed",
        ))
    }
}

fn validate_slots(slots: &Slots, supports_openai: bool) -> Result<()> {
    let valid = |s: &str| {
        !s.is_empty()
            && (s != "auto" || supports_openai)
            && !s.starts_with("codex:")
            && !s.starts_with("@codex/")
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@/:._-[]".contains(&b))
    };
    if slots.main == "inherit"
        || slots.small == "inherit"
        || ![&slots.main, &slots.small, &slots.subagent]
            .into_iter()
            .all(|s| valid(s))
    {
        return Err(CliError::invalid(
            "invalid_model_slot",
            "Invalid model slot. Only subagent can use inherit",
        ));
    }
    for (name, model) in slots.named() {
        if model.is_some_and(|id| id == "inherit" || !valid(id)) {
            return Err(CliError::invalid(
                "invalid_model_slot",
                "Invalid model slot. Only subagent can use inherit",
            )
            .with_safe_detail(name));
        }
    }
    Ok(())
}

pub(crate) fn select<'a>(
    config: &'a Config,
    env: &Environment,
    cli: Option<&str>,
) -> Result<(&'a str, &'a Profile)> {
    // Return the canonical configuration key even when the name comes from the environment.
    let chosen = if let Some(cli) = cli {
        cli
    } else {
        env.text("CCPORT_PROFILE")?
            .unwrap_or(&config.default_profile)
    };
    config.get(chosen)?;
    Ok(config
        .profiles
        .get_key_value(chosen)
        .map(|(name, item)| (name.as_str(), item))
        .expect("validated profile"))
}

pub(crate) struct ResolvedLaunch {
    pub(crate) mode: LaunchMode,
    pub(crate) config_mode: ConfigMode,
    pub(crate) slots: Slots,
    pub(crate) effort: Option<String>,
    pub(crate) context: Option<u32>,
    pub(crate) compact: Option<u32>,
    pub(crate) auto_compact: Option<AutoCompact>,
    pub(crate) share_sessions: Option<bool>,
}

pub(crate) fn launch_options(
    profile: &Profile,
    env: &Environment,
    launch: &Launch,
    args: &crate::launch::argv::ClaudeArgs,
) -> Result<ResolvedLaunch> {
    let mode = if launch.direct {
        LaunchMode::Direct
    } else {
        profile.launch_mode
    };
    if mode == LaunchMode::Direct && profile.providers.as_slice() != ["glm"] {
        return Err(CliError::invalid(
            "direct_requires_glm_only",
            "--direct requires a single-provider GLM profile",
        ));
    }
    let config_mode = if let Some(value) = launch.config_mode {
        value
    } else {
        match env.text("CCPORT_CONFIG_MODE")? {
            Some("isolated") => ConfigMode::Isolated,
            Some("ephemeral") => ConfigMode::Ephemeral,
            None => profile.config_mode,
            _ => {
                return Err(CliError::invalid(
                    "invalid_config_mode",
                    "Configuration mode must be isolated or ephemeral",
                ));
            }
        }
    };
    if profile.is_mixed() && config_mode != ConfigMode::Isolated {
        return Err(CliError::invalid(
            "mixed_requires_isolated",
            "Mixed launches require isolated mode",
        ));
    }
    let slots = profile.effective_slots(env, args.model.as_deref())?;
    validate_slots(&slots, profile.providers.iter().any(|id| id == "openai"))?;
    let positive = |name| -> Result<Option<u32>> {
        match env.text(name)? {
            Some(value) => value
                .parse::<u32>()
                .ok()
                .filter(|value| *value > 0)
                .map(Some)
                .ok_or_else(|| {
                    CliError::invalid(
                        "invalid_context_limit",
                        "Context and compaction limits must be positive integers",
                    )
                }),
            None => Ok(None),
        }
    };
    let effort = match &args.effort {
        Some(value) => Some(value.clone()),
        None => env.text("CCPORT_EFFORT")?.map(str::to_owned),
    };
    if effort
        .as_deref()
        .is_some_and(|value| value != "none" && ccport_proxy::EffortId::new(value).is_err())
    {
        return Err(CliError::invalid("invalid_effort", "Invalid effort value"));
    }
    let share_sessions = match env.text("CCPORT_SHARE_SESSIONS")? {
        Some("0") => Some(false),
        Some("1") => Some(true),
        None => None,
        _ => {
            return Err(CliError::invalid(
                "invalid_sharing_value",
                "CCPORT_SHARE_SESSIONS must be 0 or 1",
            ));
        }
    };
    Ok(ResolvedLaunch {
        mode,
        config_mode,
        slots,
        effort,
        context: positive("CCPORT_MAX_CONTEXT_TOKENS")?,
        compact: positive("CCPORT_COMPACT_WINDOW")?,
        auto_compact: profile.auto_compact,
        share_sessions,
    })
}

pub(crate) fn runtime_config(
    config: &Config,
    policy: &ProfileRoutingPolicy,
    paths: &Paths,
    env: &Environment,
    auth_override: Option<(ProviderId, Source)>,
) -> Result<RuntimeConfig> {
    let mut runtime = RuntimeConfig::new(StatePaths {
        state_dir: paths.state.clone(),
        diagnostics_dir: paths.state.join("diagnostics"),
    });
    if let Some(raw) = env.text("CCPORT_OPENAI_MAX_CONCURRENT")? {
        runtime.openai.max_concurrent = raw.parse::<usize>().map_err(|_| {
            CliError::invalid(
                "invalid_openai_concurrency",
                "CCPORT_OPENAI_MAX_CONCURRENT must be a nonnegative integer",
            )
        })?;
    }
    if auth_override.is_some_and(|(p, _)| !policy.bindings.contains_key(&p)) {
        return Err(CliError::invalid(
            "provider_not_in_profile",
            "The requested provider is not part of this profile",
        ));
    }
    for (&p, id) in &policy.bindings {
        let credential = config.credentials.get(id.as_str()).ok_or_else(|| {
            CliError::invalid("invalid_credential_binding", "Missing credential binding")
        })?;
        runtime.credentials.push(
            credential.binding(
                id.clone(),
                p,
                auth_override
                    .filter(|(provider, _)| *provider == p)
                    .map(|(_, source)| source),
                paths,
                env,
            )?,
        );
    }
    Ok(runtime)
}

pub(crate) fn claude_dir(root: &Path, name: &str) -> PathBuf {
    root.join("profiles").join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ccport_proxy::CredentialMode;

    #[test]
    fn keychain_is_selected_only_when_explicitly_requested() {
        let temp = tempfile::tempdir().unwrap();
        let env = Environment::fixture(&[("HOME", temp.path().as_os_str())]);
        let paths = Paths::resolve(&env, temp.path().to_owned()).unwrap();
        {
            let provider = ProviderId::Glm;
            for (source, expected) in [
                (Source::Auto, OwnedBackend::File),
                (Source::File, OwnedBackend::File),
                (Source::Keychain, OwnedBackend::Keychain),
            ] {
                let credential = Credential {
                    provider: provider.as_str().into(),
                    source,
                    auth_file: None,
                    env_var: None,
                };
                let resolve = |override_source| {
                    credential
                        .binding(
                            CredentialProfileId::new("fixture").unwrap(),
                            provider,
                            override_source,
                            &paths,
                            &env,
                        )
                        .unwrap()
                        .source
                        .mode()
                };
                assert_eq!(resolve(None), CredentialMode::Owned(expected));
                assert_eq!(
                    resolve(Some(Source::Auto)),
                    CredentialMode::Owned(OwnedBackend::File)
                );
                assert_eq!(
                    resolve(Some(Source::Keychain)),
                    CredentialMode::Owned(OwnedBackend::Keychain)
                );
            }
        }
        // Check only which store is selected without opening files or the macOS Keychain.
        assert!(!paths.state.exists());
    }
}
