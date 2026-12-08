# cc-port

[日本語 (Japanese)](README.ja.md)

`ccport` is an unofficial tool for managing Claude Code launches, profiles, and a local proxy. It separates OpenAI (Sign in with ChatGPT), GLM, and Claude connection paths into profiles and uses only the path you select. It is not sponsored, endorsed, or officially supported by OpenAI, Anthropic, or any provider. Technical compatibility is distinct from permission under provider terms; this documentation does not claim approval for any integration.

## Quick install

Install the `ccport` binary for your OS and CPU from GitHub Releases. The installer verifies its SHA-256 checksum and installs it to `~/.local/bin`.

```sh
curl -fsSL https://raw.githubusercontent.com/t3ta/cc-port/main/install.sh | bash
```

The installer does not modify shell configuration or credentials. It replaces an existing regular `ccport` file only in a directory you own that is not writable by other users. It also checks parent directories. If the install directory is not on `PATH`, it prints instructions for adding it. To pin a release tag or install directory, pass options such as `| bash -s -- --version vX.Y.Z --install-dir "$HOME/.local/bin"`. `--dry-run` does not download, build, or install anything.

If a release is not available, or the Linux glibc on your system is incompatible with the prebuilt binary, install from source:

```sh
git clone https://github.com/t3ta/cc-port.git && cd cc-port && ./install.sh
```

You can also install directly with Cargo:

```sh
cargo install --git https://github.com/t3ta/cc-port ccport-cli --locked
```

## Usage

| Path | Purpose and data flow |
| --- | --- |
| Standalone profile (OpenAI or GLM) | Connect Claude Code to one selected provider. `launch --profile glm --direct` connects directly to GLM's official Anthropic-compatible endpoint and passes GLM credentials to the Claude child process. OpenAI SIWC is available only through ccport-managed `launch` (`ManagedLaunch`), not standalone `serve`; MCP is permitted only through the managed `ManagedLaunch` surface. GLM behavior remains unchanged. |
| Vanilla Claude + `ccport mcp` | Keep Claude Code connected directly to Anthropic while delegating individual tasks to OpenAI SIWC, an eligible mixed profile, or GLM through a stdio MCP server. The MCP server listens only on stdio; a delegation communicates with the selected provider. |
| Integrated proxy `mixed` | Switch providers with `/model` in one session containing OpenAI, GLM, and Claude. This explicitly mixes providers, so conversation history and tool results may be sent to another provider. Initial confirmation and `allow_cross_provider = true` are required. |

These paths have distinct data boundaries. Connectivity does not imply permission under a provider's terms or contractual compliance. Review the terms below.

## Requirements

- Prebuilt binaries are available for macOS (Apple Silicon / Intel) and Linux (x86_64 / ARM64, including WSL). Native Windows is not supported.
- The installer requires `bash`. Release installation requires `curl`, `tar`, and `sha256sum` or `shasum`; source installation requires the Rust toolchain.
- Normal use requires the Claude Code CLI and an account/credentials for the provider you use.

## First-time setup

Once `ccport` is on `PATH`, initialize its configuration. Installation and initialization do not create credentials.

```sh
ccport --version
ccport profiles init
ccport profiles list
ccport doctor
```

Configuration is normally stored at `${XDG_CONFIG_HOME:-$HOME/.config}/cc-port/config.toml`, state at `${XDG_STATE_HOME:-$HOME/.local/state}/cc-port`, and Claude profile settings are isolated in ccport-managed directories. See the configuration file and CLI help for supported environment variables such as `CCPORT_CONFIG_FILE`.

After configuring profiles and credentials, you can use commands such as:

```sh
ccport auth login --provider openai --profile openai
ccport models --profile openai --refresh
ccport auth login --provider glm --profile glm
ccport auth status
ccport models
ccport launch --profile openai
ccport launch --profile glm --direct
ccport serve --profile glm
ccport doctor --profile openai
```

Authentication flows vary by provider. Set a GLM API key through a supported secure method such as an interactive prompt; do not put it in command arguments or shell history. By default, `models` and `doctor` inspect local information only. `models --refresh` explicitly fetches remote model information, while `doctor --live` probes the selected provider; both perform network communication beyond the default behavior. `serve` runs a foreground, loopback-only proxy.

For an `isolated` profile that uses `claude-cli`, `ccport auth login` does not sign in on your behalf, and `ccport auth status` does not verify your sign-in. If needed, run `ccport launch --profile <name> --config-mode isolated` and sign in inside that Claude Code session. Mixed profiles still ask for consent on the first interactive launch. If a launch stops because an OpenAI slot has no cached models, follow the launch diagnostic before trying again.

`ccport models` shows the selected profile’s model list, resolved slot assignments, and available aliases such as `@glm/main`, `@glm/subagent`, `@glm/small`, and OpenAI’s `auto`. Use `ccport models --all` to inspect every configured profile without changing the default. Add `--json` for structured output or `--refresh` to update the OpenAI cache once per credential binding.

`ccport launch` reports the initial `main` and `small` routes on stderr, for example:

```text
ccport: Initial model routes: main -> claude:claude-opus-5-5 via proxy; small -> glm:glm-5.3 via proxy
```

The line shows the provider and upstream model ID, and also the Claude Code model ID for variants such as OpenAI `-fast`. `small` is the ccport slot passed as `ANTHROPIC_SMALL_FAST_MODEL`, not the `haiku` slot. The line describes the launch plan, not a record of requests, fallback, or later `/model` changes. To set the initial `main` model, use `--model` (for example, `ccport launch --profile mixed -- --model openai:gpt-6.2-sol`), `CCPORT_MODEL`, or the profile's `slots.main`, in that order. The profile's Claude Code `settings.json` `model` value does not select ccport's initial route.

## Clone and customize a profile

Use these commands to create a project-specific variant without editing TOML by hand:

```sh
ccport profiles init project --from mixed
ccport profiles set project slots.main claude-opus-5-5
ccport profiles set project claude_models claude-opus-5-5
ccport profiles show project
```

When no configuration file exists, `init <name> --from <source>` uses the built-in profiles as its starting point. The clone points to the same credential bindings, but does not copy credential data, isolated settings, or mixed-profile consent. Choose an unused name: cloning refuses to overwrite a profile or reuse its leftover isolated settings or consent. The default profile stays unchanged.

`profiles set` edits a profile in a saved configuration. Use one model for any of `slots.main`, `slots.subagent`, `slots.small`, `slots.fable`, `slots.opus`, `slots.sonnet`, or `slots.haiku`. For `claude_models`, give 1 to 1,000 space-separated canonical Claude IDs to replace the entire allowlist. Changes are checked before saving; they can reformat the TOML file and do not contact providers. Use `ccport models --profile project` to check local model resolution and `ccport doctor --profile project` to check your setup and credential status.

## OpenAI SIWC privacy and account controls

The v2 `openai` profile uses `source = "siwc"` and a separate `<state_dir>/siwc/` store (directories `0700`, files `0600`). Before first login, ccport presents a privacy and plan-use notice in `/dev/tty` and requires explicit consent before starting OAuth. SIWC access and refresh tokens remain inside ccport and are never passed to child-process environments or files. Managed launch shows `Using ChatGPT plan` and the [Usage page](https://chatgpt.com/settings/usage). This does not promise a fixed weekly reset period. `auth logout` clears the local session and attempts remote revocation; `auth logout --forget-registration` also removes the local registration. Local logout does not disconnect the app registration remotely: use ChatGPT Settings to disconnect it.

OpenAI's official SIWC flow supports Authorization Code + PKCE over an IPv4 loopback redirect (no device-code flow). On headless or SSH hosts without a local browser, you can either fix the loopback port for SSH port forwarding (`ssh -L 1455:127.0.0.1:1455 <host>` + `ccport auth login --provider openai --callback-port 1455`) or paste the browser's final redirect URL without forwarding (`ccport auth login --provider openai --manual-callback`). After a usable OpenAI SIWC login completes, `auth login` automatically refreshes the local OpenAI model catalog (best-effort); you can also refresh explicitly anytime with `ccport models --profile openai --refresh`.

## Provider and authentication support

| Provider | Standalone proxy | Direct connection | Mixed profile |
| --- | --- | --- | --- |
| OpenAI (Sign in with ChatGPT) | SIWC through managed `launch` only; standalone `serve` rejects SIWC; MCP is allowed only through managed execution. | Not applicable. | Supported through managed launch/MCP; model choice is dynamic after explicit catalog refresh when models are available. |
| GLM | Supported. The local proxy uses the selected GLM credential. | Supported with `launch --profile glm --direct`; the key is passed to the child process. | Supported, but review Z.AI Coding Plan terms separately. |
| Claude | Passthrough using the official Claude Code login. | Vanilla Claude connection and `ccport mcp` delegation. | Supported, including passthrough to Claude. |

For GLM, `ccport auth` manages credentials owned by ccport. The default `source = "auto"` is equivalent to `source = "file"` on both macOS and Linux. Credentials are stored under `${XDG_STATE_HOME:-$HOME/.local/state}/cc-port/credentials/` with directory permissions `0700` and credential-file permissions `0600`. To use the macOS Keychain, explicitly set `source = "keychain"` in the relevant `[credentials.*]` section. Credentials previously saved to Keychain through `auto` are not migrated automatically. To keep using existing credentials, explicitly select `keychain`; to switch to the file store, authenticate again with `ccport auth login`.

`ccport auth` does not copy or retrieve Claude subscription login credentials. OpenAI uses `source = "siwc"` and a separate SIWC store under `<state_dir>/siwc/`; it does not read Codex CLI credentials. GLM/OpenCode credential behavior remains as documented by its selected source.

## Delegation through MCP

Register `ccport mcp` from Claude Code as a stdio MCP server:

```sh
claude mcp add --scope user ccport -- ccport mcp
```

The server provides the `ccport_delegate` tool. SIWC profiles (`openai` and a configured `mixed` profile) are available only through its managed, short-lived local execution path (`ManagedLaunch`); standalone `serve` always rejects SIWC. MCP remains stdio-only, preserves normal permission checks, uses a session-specific ingress key, and never passes SIWC tokens to child processes. Account or registration changes invalidate prior MCP session IDs. Specify a standalone profile such as `glm` for non-SIWC delegation. `prompt` is required. The optional `direct` setting is only for GLM, `model` is optional, and `cwd` must be an absolute path to a real directory under the MCP process's startup directory. Resuming with the returned `session_id` is limited to the same MCP process and the same profile/cwd combination.

Delegation runs without an interactive prompt and keeps Claude Code’s normal tool permission constraints. ccport resolves the Claude executable from the MCP server’s startup environment, not the requested `cwd`, and removes relative entries from the child’s `PATH`. The child does not inherit arbitrary environment variables, configured MCP servers, or user hooks. On Unix, ccport stops the delegated process group when the call ends; this is not an OS sandbox. MCP responses do not include raw streams or errors. Confirm that the prompts and files handled by the tool may be sent to the selected provider.

## Custom agent definition skill (`ccport-agents`)

`ccport-agents` checks ccport profiles and model assignments, then creates Claude Code custom agent definitions. Inspect and install the bundled skill with:

```sh
ccport skills list
ccport skills show ccport-agents
ccport skills install ccport-agents --scope project
```

Choose an installation scope for your use case. The default `project` installs into the current project's `.claude/skills/`; `user` installs into `${CCPORT_SHARE_BASE:-$HOME/.claude}/skills/`; `profile` installs into `skills/` in the selected profile's isolated settings directory. If `--profile` is omitted for `profile`, the CLI's normal profile selection applies.

```sh
ccport skills install ccport-agents --scope user
ccport skills install ccport-agents --scope profile --profile openai
```

An existing `SKILL.md` with the same name is normally left untouched. Review it and pass `--force` explicitly only when you intend to replace it.

```sh
ccport skills install ccport-agents --scope project --force
```

After installation, invoke `/ccport-agents` in Claude Code. The skill's installation scope controls where the **skill** is installed, not where the generated agent definition goes. If Claude Code does not recognize the skill, start a new session.

The skill first checks local state using `ccport profiles show <profile> --json`, `ccport models --profile <profile> --json`, and `ccport doctor --profile <profile> --json`. These are offline checks. For `mixed`, it designs agents around the four `fable` / `opus` / `sonnet` / `haiku` assignments. These are built-in Claude Code model slots, not arbitrary model names.

Standard Claude Code project definitions can be placed in `<project>/.claude/agents/<name>.md`, and user-wide definitions in `~/.claude/agents/<name>.md`. ccport managed launches load only the `user` settings source, which is the profile's isolated settings directory, so project agents do not load. Place definitions in `agents/<name>.md` inside the profile's isolated settings directory (identified with `ccport profiles show`), or in `~/.claude/agents/`, which is shared by default. See [Sharing skills, agents, commands, and MCP servers](#sharing-skills-agents-commands-and-mcp-servers). After placing or changing definitions, verify reload in a new Claude Code session or managed launch.

When using `ccport_delegate` through `ccport mcp` while vanilla Claude remains directly connected, select `glm`, `openai`, or a configured `mixed` profile. SIWC requires explicit profile selection and a prior `ccport models --profile <profile> --refresh` before selecting an OpenAI model; provider approval is not implied. `cwd` must be an absolute path to a real directory under the MCP startup directory. Normal tool permission constraints remain in force, and each MCP connection handles requests serially. `session_id` history can only be resumed within the same MCP process and does not persist across processes. Confirm that prompts and target files may be sent to the selected provider.

Do not put secrets or real conversation logs in skills or agent definitions, and do not overwrite existing files without review and approval. This setup does not include real authentication or connecting to live services.

## Mixed profiles and data boundaries

To use `mixed`, the target profile must set `allow_cross_provider = true`. Profile selection priority is `--profile mixed`, `CCPORT_PROFILE=mixed`, then `default_profile` in `config.toml`. The v2 built-in default is `openai`. You can select a mixed profile for `ccport` and `ccport -p '…'`; standalone `serve` rejects SIWC profiles.

The first interactive launch asks for confirmation before sending conversation data across providers. To use a mixed profile through MCP, name the profile explicitly and confirm it first in an interactive launch. This confirmation is not provider approval. Standalone `serve` rejects mixed profiles that include SIWC. Mixed profiles cannot use `ephemeral` or `--direct`.

With mixed profiles, prompts, conversation history, and permitted tool results may be sent to the selected provider. Transfers of reasoning signatures or opaque data across different providers are restricted, but this does not guarantee that history stays local. Claude passthrough routes Claude requests through the proxy, so ccport is part of the data path. Bind the proxy to loopback only; do not expose it to the internet or LAN.

### Allow automatic compaction only on Claude

Add this line to the existing `[profiles.mixed]` section of `config.toml`. It requires Claude Code 2.1.295 or later.

```toml
auto_compact = "claude-only"
```

When you switch to OpenAI or GLM with `/model`, ccport blocks automatic compaction in the main session. It leaves automatic compaction on Claude and manual `/compact` on all models unchanged. During a switch or when the model is unknown, Claude Code uses its normal behavior. If a request hits the context limit, run `/compact` manually and retry.

Omit the setting to keep the existing behavior. It does not apply to MCP delegation, launches with hooks disabled, or launches with an explicit fallback model. It does not change compaction thresholds.

### Claude Gateway behavior

ccport starts the official, unmodified Claude Code binary. Claude Code handles its own sign-in; ccport does not copy or store its OAuth credentials. When using the loopback gateway, ccport forwards Claude's `Authorization`, `anthropic-version`, and `anthropic-beta` values to Anthropic, including the OAuth-related beta values. See the [gateway protocol](https://code.claude.com/docs/en/llm-gateway-protocol) and [legal and compliance guidance](https://code.claude.com/docs/en/legal-and-compliance).

When a Claude-bound turn needs no cross-provider history adaptation, ccport forwards its request body byte for byte. When a mixed turn requires adaptation, ccport applies cross-provider restrictions, reserializes the request as JSON, and marks the gateway response with `x-ccport-history-adapted: 1`. This is not unconditional passthrough in mixed mode.

Claude Code settings isolation is not an OS sandbox. Hooks, MCP servers, agents, skills, and other content imported from shared sources may execute arbitrary code or send data externally; use only trusted content.

### Sharing skills, agents, commands, and MCP servers

Isolated profiles start Claude Code with `--setting-sources user`, so Claude Code reads the profile directory as its user settings: its `settings.json`, `skills/`, `agents/`, and `commands/`. The generated `--settings` file then carries only the shared settings that the profile's `settings.json` does not define, so changing the value of a key the profile already defines takes effect during a session, as it does in a vanilla Claude Code session. That split is fixed at launch: adding a key that the shared settings also define, or removing one the profile defined, takes effect after you relaunch. The `[sharing]` table controls what ccport brings in from `${CCPORT_SHARE_BASE:-$HOME/.claude}`:

| Key | Default | Effect |
| --- | --- | --- |
| `skills`, `agents`, `commands` | `true` | Link each entry of the shared `skills/`, `agents/`, and `commands/` directories into the profile. |
| `mcp` | `false` | Pass the user-scope `mcpServers` of Claude Code's global config with `--mcp-config`: `~/.claude.json`, or `<share base>/.claude.json` when `CCPORT_SHARE_BASE` is set. ccport passes the file path and never copies it, because server definitions may contain tokens. Local-scope servers (`claude mcp add` without `--scope user`) are not shared; ccport prints a warning when the current project has any. Servers that use OAuth need to be authenticated again inside the profile. |

If the profile's own `settings.json` contains reserved keys (for example `apiKeyHelper` or `ANTHROPIC_*` variables in `env`), Claude Code would read them unfiltered, so ccport keeps every settings source off, prints a warning, and the profile's skills, agents, and commands do not load. Settings that disable hooks (`disableAllHooks`, `allowManagedHooksOnly`, including ones passed with `--settings`), `permissions.defaultMode = "bypassPermissions"`, non-string `env` values in the profile's `settings.json` (Claude Code accepts only strings, while ccport converts them), the `--bare` and `--safe-mode` options, and `env` passed with `--settings` that sets a variable the profile's `settings.json` also sets (so the explicit value still wins) are treated the same way. Because Claude Code reloads user settings during a session, ccport also registers a `ConfigChange` hook that blocks any later change to that file which adds reserved keys. Project settings, project skills, and `.mcp.json` are not loaded. `ccport mcp` delegations always run with no settings source and no MCP servers. Built-in features that depend on a first-party Anthropic login, and claude.ai connectors, may still differ from a vanilla Claude Code session.

### Assigning model slots individually

For an OpenAI profile, first refresh its model catalog explicitly with `ccport models --profile openai --refresh`; managed launch does not fetch it implicitly. Refresh the relevant profile before selecting an OpenAI model in `mixed` as well. In `config.toml`, you can assign `fable`, `opus`, `sonnet`, and `haiku` individually while keeping `main`, `subagent`, and `small`. The following is a `mixed` example using GLM models in the starting slots. Choose an OpenAI model from the refreshed catalog when you want to use OpenAI. Remove the `slots = { ... }` line inside the initial `[profiles.mixed]` section, then append this table to the end of the file:

```toml
[profiles.mixed.slots]
main = 'glm:glm-5.4'
subagent = 'inherit'
small = 'glm:glm-5.4'
fable = 'glm:glm-5.4'
opus = 'claude-opus-5-5'
sonnet = 'glm:glm-5.4'
haiku = 'glm:glm-5.4'
```

`CCPORT_DEFAULT_FABLE_MODEL`, `CCPORT_DEFAULT_OPUS_MODEL`, `CCPORT_DEFAULT_SONNET_MODEL`, and `CCPORT_DEFAULT_HAIKU_MODEL` take precedence over the corresponding TOML settings. If neither is set, `fable` / `opus` use `main`, `sonnet` uses `subagent` (`main` when `inherit` is set), and `haiku` uses `small`. Check the local catalog and resolved slots with `ccport models --profile mixed`.

On a profile that includes Claude, any canonical `claude-*` ID can be used in a slot or with `--model` without a catalog update, unless `claude_models` sets an explicit allowlist. GLM profiles likewise accept canonical `glm:glm-*` IDs, except `glm:glm-5.2-highspeed`, which requires an alias targeting it as an opt-in. Unlisted IDs are passed to the provider without confirming that the provider offers them. For an unlisted GLM model in direct mode, pass `--effort none` because its supported effort levels are unknown. OpenAI models still come only from the refreshed SIWC catalog.

Cached OpenAI models that advertise priority processing also appear as `openai:<slug>-fast`. If tier metadata is missing, ccport still offers the variant. It calls the same upstream model with `service_tier = "priority"` in the Responses request, for example `sonnet = 'openai:gpt-6-luna-fast'`. Server-listed slugs are never overwritten, and slugs already ending in `-fast` get no variant. With Sign in with ChatGPT, the upstream response can report `service_tier = "default"` even when `"priority"` was requested. Check the [Usage page](https://chatgpt.com/settings/usage) to see how requests count against your plan.

### Auto-compaction on GLM-only profiles

With Claude Code 2.1.323 or later, ccport sets the auto-compaction window per model on GLM-only profiles: for example, 800,000 tokens for `glm-5.4` and 160,000 for `glm-5-turbo`. Switching with `/model` uses the new model's window. Use `/autocompact` to see the current window; the actual trigger is below this value.

Older Claude Code versions, launches with `--bare` or `--safe-mode`, MCP delegation, and launches with an explicit `CCPORT_MAX_CONTEXT_TOKENS` or `CCPORT_COMPACT_WINDOW` retain the process-wide settings. This is separate from `auto_compact = "claude-only"` on mixed profiles.

### Optional delegation policy

Set `agent_delegation_policy = true` under `[sharing]` to register `PreToolUse` and `ConfigChange` hooks. Set `CCPORT_DELEGATION_AGENTS` at startup to a comma-separated list to allow only top-level delegations to the named agents. An empty list denies delegation. Calls whose nesting depth cannot be determined and configuration changes during a session are also denied. This does not grant permissions to Claude Code itself.

## Terms and unverified behavior

- **Z.AI Coding Plan:** Coding Plan terms may limit supported tools and use cases. ccport does not claim that using the integrated proxy, direct GLM connection, or third-party delegation is contractually permitted. Check the latest [official tool compatibility information](https://docs.z.ai/devpack/tool/others) and your terms. Technical compatibility does not imply permission, and a `doctor` warning is not proof of permission.
- **Claude:** Use of Claude subscriptions, Claude Code, passthrough, and delegation is subject to applicable terms. ccport does not copy credentials, but passthrough traffic goes through the proxy.
- **OpenAI SIWC:** Technical compatibility does not establish provider permission or approval. SIWC is supported through managed `launch` and managed MCP execution; standalone `serve` rejects it. Review the [Sign in with ChatGPT Terms](https://openai.com/policies/sign-in-with-chatgpt-terms/) and obtain any required permission independently. No approval is claimed. The `openai` profile uses `source = "siwc"`; v2 defaults to `openai`.
- **Live upstream behavior is unverified:** Automated tests use stubs and local fixtures; they do not connect to paid APIs or real accounts. Behavior across all providers and models against live services, provider approval, and contractual compliance have not been verified. Passing tests does not establish live-service behavior or provider approval.

For live testing, use authorized accounts and non-sensitive data. Test separately: (1) login and launch for each standalone profile; (2) models, effort, and effective context window for direct GLM; (3) MCP delegation and resumption while connected directly to Claude; and (4) switching in each direction with `/model` in a mixed profile. Record the Claude Code version and contract plan tested, and state the scope of verified compatibility.

## Upgrading from v0.1 to v0.2

v0.2 uses configuration `schema_version = 2`. It does not migrate old Codex credentials, open external Codex auth files, or import legacy Bash settings. Back up the v0.1 `config.toml` and move it out of the configured location before running `ccport profiles init`. Review the new configuration, reapply supported GLM and Claude settings as needed, and run `ccport auth login --provider openai` followed by `ccport models --profile openai --refresh`. The initializer does not overwrite an existing file. Do not copy legacy secrets into the new configuration.

## Security and reporting

- Do not share or publish credentials, sessions, conversation history, or configuration. Do not include keys in issues, logs, or command history.
- `auth login` / `logout` update only credentials owned by ccport. External auth files are read-only when explicitly selected. Proxy secrets are excluded from diagnostic output, but risks from local configuration and shared hooks/MCP remain.
- If you suspect a vulnerability, do not include real credentials or data in a reproduction, and do not disclose secrets in a public issue.

## Tests

Run Rust and installer checks with:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
bash -n install.sh
bash tests/install_test.sh
```

Tests use mock upstreams, temporary directories, stub CLIs, and clearly fake credentials; they do not use real accounts or paid APIs. Gitleaks is used for secret scanning.

## License and attribution

ccport is licensed under the [MIT License](LICENSE). See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for the origin, pinned revisions, and MIT license texts of incorporated upstream code. Separately installed Claude Code, provider CLIs and services, and dependency crates are subject to their respective licenses and terms.
