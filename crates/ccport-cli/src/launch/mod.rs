pub(crate) mod argv;
pub(crate) mod auto_compact;
pub(crate) mod compat;
pub(crate) mod env;
pub(crate) mod mixed;
pub(crate) mod settings;
mod stage;
pub(crate) mod supervise;

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::File,
    future::pending,
    io::{self, Write},
    os::fd::{AsFd, AsRawFd},
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    thread,
    time::Duration,
};

use ccport_proxy::{
    CatalogSnapshot, GlmDirectSpec, IngressKey, ProfileRoutingPolicy, ProxyConfig, ProxyRuntime,
    ResolveOptions,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

use crate::{
    commands::App,
    diagnostic::{CliError, Result},
    dispatch::Launch,
    platform,
    profile::{self, ConfigMode, LaunchMode, ResolvedLaunch},
};

pub(crate) struct LaunchPlan {
    pub(crate) bin: PathBuf,
    pub(crate) argv: Vec<OsString>,
    pub(crate) profile_dir: PathBuf,
    pub(crate) mode: ConfigMode,
    pub(crate) settings_override: Option<Value>,
    append: Option<argv::AppendPrompt>,
    denied_tools: BTreeSet<String>,
    auto_compact: Option<profile::AutoCompact>,
    resume: bool,
    pub(crate) models: compat::ModelPlan,
}

impl LaunchPlan {
    pub(crate) fn new(
        bin: PathBuf,
        claude_root: &Path,
        policy: &ProfileRoutingPolicy,
        catalog: &CatalogSnapshot,
        options: &ResolvedLaunch,
        mut args: argv::ClaudeArgs,
    ) -> Result<Self> {
        let models = compat::resolve(policy, catalog, options, &args)?;
        args.keep_value_boundaries(&models.main);
        Ok(Self {
            bin,
            argv: args.forwarded,
            profile_dir: profile::claude_dir(claude_root, policy.name.as_str()),
            mode: options.config_mode,
            settings_override: args.overlay,
            append: args.append,
            denied_tools: args.denied_tools,
            auto_compact: options.auto_compact,
            resume: args.resume,
            models,
        })
    }
}

pub(crate) struct Request {
    pub(crate) bin: PathBuf,
    pub(crate) options: ResolvedLaunch,
    pub(crate) sharing: settings::ShareOptions,
    pub(crate) delegation_policy: bool,
    pub(crate) args: argv::ClaudeArgs,
}

pub(crate) enum Execution {
    Attached,
    Delegated(String),
}

pub(crate) struct Outcome {
    pub(crate) code: u8,
    pub(crate) output: Option<Vec<u8>>,
    sensitive: Option<SecretString>,
}

impl Outcome {
    pub(crate) fn redact(&self, text: &str) -> String {
        let Some(secret) = self.sensitive.as_ref().map(ExposeSecret::expose_secret) else {
            return text.to_owned();
        };
        if secret.is_empty() {
            return text.to_owned();
        }
        text.replace(secret, "[redacted]")
    }

    pub(crate) fn is_sensitive(&self, text: &str) -> bool {
        self.sensitive.as_ref().is_some_and(|secret| {
            !secret.expose_secret().is_empty() && text.contains(secret.expose_secret())
        })
    }

    fn interrupted(signal: i32) -> Self {
        Self {
            code: u8::try_from(128 + signal).unwrap_or(1),
            output: None,
            sensitive: None,
        }
    }
}

impl Execution {
    fn delegated(&self) -> bool {
        matches!(self, Self::Delegated(_))
    }
}

const DRAIN: Duration = Duration::from_secs(5);
const ZAI_ORIGIN: &str = "https://api.z.ai/api/anthropic";

pub(crate) async fn run(
    app: &App<'_>,
    runtime: &ProxyRuntime,
    policy: ProfileRoutingPolicy,
    request: Request,
    execution: Execution,
) -> Result<Outcome> {
    if request.options.config_mode == ConfigMode::Ephemeral
        && (request.sharing.sessions || request.args.resume)
    {
        return Err(CliError::invalid(
            "ephemeral_session_conflict",
            "Ephemeral launches do not support session sharing or resuming existing conversations",
        ));
    }
    // Confirm the mixed profile before starting the proxy or child process.
    if policy.mode == ccport_proxy::RoutingMode::Mixed {
        if execution.delegated() {
            mixed::require_saved_consent(&app.paths.state, &policy)?;
        } else {
            mixed::confirm_for_launch(&app.paths.state, &policy, request.args.print)?;
        }
    }
    let mut signals = supervise::Signals::new()?;
    let uses_chatgpt_plan = policy.allowed.contains(&ccport_proxy::ProviderId::OpenAi);
    let resolve = ResolveOptions {
        routing: policy.clone(),
    };
    let catalog = tokio::select! {
        biased;
        signal = signals.next() => return Ok(Outcome::interrupted(signal)),
        result = runtime.catalog(&resolve) => result?,
    };
    let preview = compat::resolve(&policy, &catalog, &request.options, &request.args)?;
    if request.options.mode == LaunchMode::Direct {
        let spec = tokio::select! {
            biased;
            signal = signals.next() => return Ok(Outcome::interrupted(signal)),
            result = runtime.prepare_glm_direct(&policy, &request.options.slots.main) => result?,
        };
        if spec.endpoint != ZAI_ORIGIN
            || spec.model.upstream_id != preview.main
            || spec.model.provider != ccport_proxy::ProviderId::Glm
            || policy.bindings.get(&ccport_proxy::ProviderId::Glm)
                != Some(&spec.model.credential_profile)
        {
            return Err(CliError::failure(
                "invalid_glm_direct_spec",
                "The direct GLM model or credential binding does not match the current catalog",
            ));
        }
        let plan = LaunchPlan::new(
            request.bin,
            &app.paths.claude_root,
            &policy,
            &catalog,
            &request.options,
            request.args,
        )?;
        let reentry = execution.delegated();
        let (command, _files) = build_command(
            app,
            plan,
            &request.sharing,
            Connection::Direct(&spec),
            reentry,
            request.delegation_policy,
        )
        .await?;
        let secret = reentry.then(|| SecretString::from(spec.expose_bearer().to_owned()));
        drop(spec);
        return run_child(command, &mut signals, pending(), execution, secret).await;
    }
    env::validate_custom_headers(app.env)?;
    let ingress = IngressKey::generate()?;
    let config = ProxyConfig::for_managed_launch(policy.clone(), ingress.clone());
    let mut handle = tokio::select! {
        biased;
        signal = signals.next() => return Ok(Outcome::interrupted(signal)),
        result = runtime.start(config) => result?,
    };
    let outcome = async {
        // Revalidate against the running proxy’s catalog, which may differ from the preview.
        let ready_catalog = handle.catalog();
        let plan = LaunchPlan::new(
            request.bin,
            &app.paths.claude_root,
            &policy,
            &ready_catalog,
            &request.options,
            request.args,
        )?;
        let (command, files) = build_command(
            app,
            plan,
            &request.sharing,
            Connection::Gateway {
                addr: handle.addr(),
                ingress: &ingress,
                uses_claude: policy.allowed.contains(&ccport_proxy::ProviderId::Claude),
            },
            execution.delegated(),
            request.delegation_policy,
        )
        .await?;
        if uses_chatgpt_plan {
            startup_notice(
                "ccport: Using ChatGPT plan — Manage usage: https://chatgpt.com/settings/usage\n"
                    .into(),
            );
        }
        let secret = execution
            .delegated()
            .then(|| SecretString::from(ingress.expose_secret().to_owned()));
        let outcome = run_child(
            command,
            &mut signals,
            async {
                let _ = handle.wait().await;
            },
            execution,
            secret,
        )
        .await;
        Ok((outcome, files))
    }
    .await;
    let shutdown = handle.shutdown(DRAIN).await;
    match outcome {
        Err(error) => Err(error),
        Ok((Err(error), _)) => Err(error),
        Ok((Ok(result), _files)) => {
            shutdown?;
            Ok(result)
        }
    }
}

async fn run_child(
    command: tokio::process::Command,
    signals: &mut supervise::Signals,
    proxy_exit: impl std::future::Future<Output = ()>,
    execution: Execution,
    sensitive: Option<SecretString>,
) -> Result<Outcome> {
    // Do not start the child if a signal arrived during launch setup.
    tokio::select! {
        biased;
        signal = signals.next() => return Ok(Outcome::interrupted(signal)),
        () = std::future::ready(()) => (),
    }
    let (code, output) = match execution {
        Execution::Attached => (supervise::run(command, signals, proxy_exit).await?, None),
        Execution::Delegated(prompt) => {
            let (code, output) = supervise::capture(command, signals, proxy_exit, prompt).await?;
            (code, Some(output))
        }
    };
    Ok(Outcome {
        code,
        output,
        sensitive,
    })
}

enum Connection<'a> {
    Gateway {
        addr: std::net::SocketAddr,
        ingress: &'a IngressKey,
        uses_claude: bool,
    },
    Direct(&'a GlmDirectSpec),
}

async fn build_command(
    app: &App<'_>,
    plan: LaunchPlan,
    sharing: &settings::ShareOptions,
    connection: Connection<'_>,
    delegated: bool,
    delegation_policy: bool,
) -> Result<(tokio::process::Command, stage::SessionFiles)> {
    let LaunchPlan {
        bin,
        argv,
        profile_dir,
        mode,
        settings_override,
        append,
        mut denied_tools,
        auto_compact,
        resume,
        mut models,
    } = plan;
    // --bare and --safe-mode skip settings hooks.
    let skips_hooks = argv
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--bare" || arg == "--safe-mode");
    let mut user_fallback_configured = false;
    let mut user_compact_configured = false;
    // Without a settings source Claude Code ignores the profile's skills/, agents/ and commands/.
    let mut user_source = false;
    let mut mcp_config = None;
    let (config_dir, base) = if mode == ConfigMode::Isolated {
        let sharing = settings::ShareOptions {
            user_config: Some(app.paths.user_config.clone()),
            ..sharing.clone()
        };
        let prepared = settings::prepare(
            &profile_dir,
            &app.paths.shared_root,
            &app.paths.cwd,
            &sharing,
        )
        .map_err(settings_error)?;
        for warning in &prepared.warnings {
            startup_notice(format!("ccport: warning: {warning}\n"));
        }
        // Delegated runs keep every settings source off so profile hooks and assets never load.
        user_source = prepared.user_source && !delegated;
        let hooks_disabled = [Some(&prepared.overlay), settings_override.as_ref()]
            .into_iter()
            .flatten()
            .any(hooks_disabled);
        if user_source && skips_hooks {
            startup_notice(
                "ccport: warning: --bare and --safe-mode skip hooks, so skills, agents, and commands in the profile are not loaded\n".into(),
            );
            user_source = false;
        }
        if user_source && hooks_disabled {
            // The settings change guard could not run, so the profile must not be a live source.
            startup_notice(
                "ccport: warning: launch settings disable hooks, so skills, agents, and commands in the profile are not loaded\n".into(),
            );
            user_source = false;
        }
        if user_source
            && overrides_profile_env(
                &prepared.overlay,
                &prepared.shared_only,
                settings_override.as_ref(),
            )
        {
            // Explicit env reaches Claude Code only through the child environment, and the
            // profile's env in the user source would overwrite it there.
            startup_notice(
                "ccport: warning: --settings sets env that the profile also sets, so skills, agents, and commands in the profile are not loaded\n".into(),
            );
            user_source = false;
        }
        mcp_config = prepared.mcp_config.filter(|_| !delegated);
        let base = if user_source {
            // Claude Code reads the profile's own values directly, so put them through the same
            // checks the generated settings get (unsafe env, bypassPermissions, credentials).
            user_fallback_configured = prepared.overlay.get("fallbackModel").is_some();
            user_compact_configured = prepared.overlay.get("autoCompactWindow").is_some();
            stage::validate(prepared.overlay, settings_override.clone())?;
            prepared.shared_only
        } else {
            prepared.overlay
        };
        (profile_dir, base)
    } else {
        let dir = app
            .env
            .get("CLAUDE_CONFIG_DIR")
            .filter(|path| !path.is_empty())
            .map_or_else(
                || app.paths.home.join(".claude"),
                |path| app.paths.cwd.join(path),
            );
        let base = settings::ephemeral_overlay(&dir).map_err(settings_error)?;
        (dir, base)
    };
    let mut child_env = env::isolated(app.env, &config_dir);
    let mut overlay = stage::overlay(base, settings_override, &mut child_env, delegated)?;
    if delegated {
        env::restrict_for_delegation(&mut child_env);
    }
    if delegation_policy {
        crate::commands::hook::install(&mut overlay, app.env)?;
    }
    if user_source {
        // Claude Code reloads user settings during a session; re-check each change.
        crate::commands::hook::install_user_settings_guard(
            &mut overlay,
            &config_dir.join("settings.json"),
        )?;
    }
    if let Some(window) = models
        .glm_compact_windows
        .values()
        .copied()
        .min()
        .filter(|window| *window >= 100_000) // modelSettings requires at least 100k.
        && !delegated
        && !skips_hooks
        && auto_compact::supported(
            &bin,
            &app.paths.cwd,
            &child_env,
            auto_compact::MODEL_WINDOWS_MIN_VERSION,
        )
        .await
    {
        let model_settings: serde_json::Map<String, Value> = models
            .glm_compact_windows
            .iter()
            .map(|(id, window)| (id.clone(), serde_json::json!({"autoCompactWindow": window})))
            .collect();
        // Use the conservative default for unlisted IDs only if no window was configured.
        if !user_compact_configured && overlay.get("autoCompactWindow").is_none() {
            overlay["autoCompactWindow"] = serde_json::json!(window);
        }
        settings::merge_values(
            &mut overlay,
            serde_json::json!({"modelSettings": model_settings}),
        );
        // The global environment variables would cap every model and override modelSettings.
        // Let Claude Code report context usage instead of rewriting it using the old minima.
        models.context = None;
        models.compact = None;
        child_env.insert(
            crate::commands::statusline::NATIVE_USAGE_ENV.into(),
            "1".into(),
        );
    }
    let files = stage::SessionFiles::new()?;
    if matches!(auto_compact, Some(profile::AutoCompact::ClaudeOnly)) && !delegated {
        if skips_hooks
            || hooks_disabled(&overlay)
            || models.fallback.is_some()
            || overlay.get("fallbackModel").is_some()
            || user_fallback_configured
        {
            startup_notice("ccport: warning: auto_compact = 'claude-only' is unavailable when hooks are disabled or a fallback model is configured\n".into());
        } else if !auto_compact::supported(
            &bin,
            &app.paths.cwd,
            &child_env,
            auto_compact::SWITCH_HOOKS_MIN_VERSION,
        )
        .await
        {
            startup_notice("ccport: warning: auto_compact = 'claude-only' requires Claude Code 2.1.295 or later\n".into());
        } else {
            auto_compact::install(
                &mut overlay,
                &files,
                (!resume).then_some(models.main.as_str()),
            )?;
        }
    }
    let mut args = vec![
        OsString::from("--setting-sources"),
        OsString::from(if user_source { "user" } else { "" }),
        OsString::from("--settings"),
        files.settings(&overlay)?.into_os_string(),
    ];
    if let Some(path) = mcp_config {
        args.extend(["--mcp-config".into(), path.into_os_string()]);
    }
    if delegated {
        args.extend([
            "--strict-mcp-config".into(),
            "--mcp-config".into(),
            r#"{"mcpServers":{}}"#.into(),
        ]);
    }
    let route = match connection {
        Connection::Gateway {
            addr,
            ingress,
            uses_claude,
        } => {
            env::gateway(app.env, &mut child_env, addr, ingress, uses_claude)?;
            if let Some(append) = append {
                args.push(append.into_argv());
            }
            "proxy"
        }
        Connection::Direct(spec) => {
            child_env.insert("ANTHROPIC_BASE_URL".into(), spec.endpoint.clone().into());
            child_env.insert("ANTHROPIC_AUTH_TOKEN".into(), spec.expose_bearer().into());
            let user = append
                .map(|input| input.contents(&app.paths.cwd))
                .transpose()?;
            let hint = spec.system_prompt_append.unwrap_or("When a deferred tool name is known, use ToolSearch with select:<ToolName> to load its schema.");
            args.extend([
                OsString::from("--append-system-prompt-file"),
                files.append_prompt(user, hint)?.into_os_string(),
            ]);
            denied_tools.extend(spec.disabled_tools.iter().map(|name| (*name).to_owned()));
            "direct"
        }
    };
    env::select_models(&mut child_env, &models);
    args.extend(["--model".into(), models.main.into()]);
    if let Some(fallback) = models.fallback {
        args.extend(["--fallback-model".into(), fallback.into()]);
    }
    if let Some(effort) = models.effort {
        args.extend(["--effort".into(), effort.into()]);
    }
    if let Some(denied) = argv::tool_deny_arg(&denied_tools) {
        args.push(denied);
    }
    args.extend(argv);
    let mut command = tokio::process::Command::new(bin);
    command
        .args(args)
        .env_clear()
        .envs(child_env)
        .current_dir(&app.paths.cwd);
    if !delegated {
        let [main, small] = models.initial_routes;
        startup_notice(format!(
            "ccport: Initial model routes: main -> {main} via {route}; small -> {small} via {route}\n"
        ));
    }
    Ok((command, files))
}

fn startup_notice(message: String) {
    static WRITER: Mutex<()> = Mutex::new(());
    let Ok(fd) = io::stderr().as_fd().try_clone_to_owned() else {
        return;
    };
    let mut readiness = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: poll receives one initialized record and the owned descriptor remains open.
    if unsafe { libc::poll(&mut readiness, 1, 0) } != 1 || readiness.revents != libc::POLLOUT {
        return;
    }
    // Readiness can change before the write. Use a separate thread and descriptor so the
    // launch does not wait indefinitely or modify the child's inherited descriptor flags.
    let (finished, written) = mpsc::channel();
    if thread::Builder::new()
        .spawn(move || {
            // If a previous write is still stalled, do not accumulate blocked writers.
            let Ok(writer_guard) = WRITER.try_lock() else {
                return;
            };
            let _ = File::from(fd).write_all(message.as_bytes());
            drop(writer_guard);
            let _ = finished.send(());
        })
        .is_ok()
    {
        let _ = written.recv_timeout(Duration::from_millis(100));
    }
}

fn hooks_disabled(settings: &Value) -> bool {
    ["disableAllHooks", "allowManagedHooksOnly"]
        .iter()
        .any(|key| {
            settings
                .get(*key)
                .is_some_and(|value| value.as_bool() != Some(false))
        })
}

/// Whether explicit `--settings` env sets a variable that the profile's own settings file sets.
/// The profile's keys are those the merged overlay has and the shared-only settings lack.
fn overrides_profile_env(overlay: &Value, shared_only: &Value, explicit: Option<&Value>) -> bool {
    let Some(explicit) = explicit
        .and_then(|value| value.get("env"))
        .and_then(Value::as_object)
    else {
        return false;
    };
    let Some(merged) = overlay.get("env").and_then(Value::as_object) else {
        return false;
    };
    let shared = shared_only.get("env").and_then(Value::as_object);
    explicit.keys().any(|key| {
        merged.contains_key(key) && !shared.is_some_and(|shared| shared.contains_key(key))
    })
}

fn settings_error(error: settings::SettingsError) -> CliError {
    let diagnostic = match error.kind() {
        settings::SettingsError::Io(_) => CliError::failure(
            "launch_settings_io",
            "Could not read or write launch settings",
        ),
        settings::SettingsError::InvalidSessions => CliError::invalid(
            "session_sharing_conflict",
            "Session sharing is incompatible with the launch mode",
        ),
        _ => CliError::invalid(
            "invalid_launch_settings",
            "Could not use the launch settings",
        ),
    };
    diagnostic.with_safe_detail(error)
}

pub(crate) fn info(app: &App<'_>, launch: &Launch) -> Option<Result<u8>> {
    if launch.profile.is_some()
        || launch.direct
        || launch.config_mode.is_some()
        || !argv::information_only(&launch.claude_args)
    {
        return None;
    }
    Some((|| {
        let bin = require_claude(app)?;
        app.child
            .run(
                &bin,
                &launch.claude_args,
                &env::inherited(app.env),
                &app.paths.cwd,
            )
            .map_err(|_| {
                CliError::failure(
                    "claude_start_error",
                    "Could not run the Claude Code information command",
                )
            })
    })())
}

pub(crate) fn require_claude(app: &App<'_>) -> Result<PathBuf> {
    let bin = platform::claude_bin(app.env, app.paths).ok_or_else(|| {
        CliError::invalid(
            "claude_missing",
            "Install Claude Code or set CCPORT_CLAUDE_BIN",
        )
    })?;
    if std::env::current_exe().is_ok_and(|current| platform::same_file(&current, &bin)) {
        return Err(CliError::invalid(
            "recursive_claude_bin",
            "The Claude Code executable cannot be ccport itself",
        ));
    }
    Ok(bin)
}

#[cfg(all(test, unix))]
mod tests {
    use ccport_proxy::{CredentialState, ResolveOptions};
    use std::{ffi::OsStr, fs, os::unix::fs::PermissionsExt};

    use super::*;
    use crate::{
        commands::{LocalRuntime, fixture::Fake},
        config,
        platform::{ChildRunner, Environment, Paths, SystemChild},
    };

    #[test]
    fn explicit_env_conflicts_only_with_keys_the_profile_sets() {
        use serde_json::json;
        let overlay = json!({"env":{"PROFILE":"p","SHARED":"s"}});
        let shared_only = json!({"env":{"SHARED":"s"}});
        let conflicts =
            |explicit: Value| overrides_profile_env(&overlay, &shared_only, Some(&explicit));
        assert!(conflicts(json!({"env":{"PROFILE":"x"}})));
        // Shared values travel in the generated settings, where explicit env already wins.
        assert!(!conflicts(json!({"env":{"SHARED":"x"}})));
        assert!(!conflicts(json!({"env":{"NEW":"x"}})));
        assert!(!conflicts(json!({"permissions":{}})));
        assert!(!overrides_profile_env(&overlay, &shared_only, None));
        assert!(overrides_profile_env(
            &overlay,
            &json!({}),
            Some(&json!({"env":{"SHARED":"x"}}))
        ));
    }

    #[tokio::test]
    async fn isolated_plan_uses_model_ids_and_can_run_a_hermetic_child() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let bin = home.join("claude");
        fs::write(&bin, "#!/bin/sh\n[ \"$1\" = -p ] && [ \"$2\" = 'prompt with spaces' ] && [ \"$CLAUDE_CONFIG_DIR\" = \"$HOME/.config/cc-port/claude/profiles/openai\" ] && [ -z \"$ANTHROPIC_API_KEY\" ] || exit 9\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let environment = Environment::fixture(&[
            ("HOME", home.as_os_str()),
            ("ANTHROPIC_API_KEY", OsStr::new("fake-secret")),
            ("CCPORT_MODEL", OsStr::new("openai:gpt-fixture")),
            ("CCPORT_SMALL_MODEL", OsStr::new("openai:gpt-fixture")),
        ]);
        let paths = Paths::resolve(&environment, home.to_owned()).unwrap();
        let config = config::load(&paths.config).unwrap().config;
        let (name, profile) = profile::select(&config, &environment, None).unwrap();
        let policy = profile.policy(name).unwrap();
        let mut launch = Launch {
            claude_args: vec!["-p".into(), "prompt with spaces".into()],
            ..Launch::default()
        };
        let args = argv::inspect(std::mem::take(&mut launch.claude_args), home, false).unwrap();
        let options = profile::launch_options(profile, &environment, &launch, &args).unwrap();
        let snapshot = Fake {
            credential: CredentialState::Usable,
            fail: false,
        }
        .catalog(&ResolveOptions {
            routing: policy.clone(),
        })
        .await
        .unwrap();
        let plan =
            LaunchPlan::new(bin, &paths.claude_root, &policy, &snapshot, &options, args).unwrap();
        assert_eq!(plan.models.main, "openai:gpt-fixture");
        assert_eq!(plan.models.small, "openai:gpt-fixture");
        assert_eq!(plan.models.subagent, None);
        assert_eq!(plan.models.fallback, None);
        assert_eq!(plan.models.effort, None);
        assert_eq!(plan.models.context, Some(200_000));
        assert_eq!(plan.models.compact, Some(160_000));
        assert_eq!(plan.mode, ConfigMode::Isolated);
        assert!(plan.settings_override.is_none());
        assert!(!plan.profile_dir.exists());
        fs::create_dir(&paths.shared_root).unwrap();
        let opts = config.sharing.options(options.share_sessions);
        let prepared =
            settings::prepare(&plan.profile_dir, &paths.shared_root, home, &opts).unwrap();
        assert!(prepared.warnings.is_empty());
        assert!(prepared.overlay.is_object());
        let child_env = env::isolated(&environment, &plan.profile_dir);
        assert_eq!(
            SystemChild
                .run(&plan.bin, &plan.argv, &child_env, home)
                .unwrap(),
            0
        );
    }
}
