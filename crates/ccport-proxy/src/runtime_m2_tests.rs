use std::{convert::Infallible, time::Duration};

use axum::{
    Router,
    body::{Body, Bytes},
    response::IntoResponse,
    routing::post,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::{
    AuthEvent, ImagePruning, IngressKey, OwnedBackend, ReasoningPortability, SecretString,
    StatePaths,
};

const DUMMY: &str = "unit-test-placeholder";

fn fixture(
    temp: &tempfile::TempDir,
    provider: ProviderId,
    source: CredentialSource,
) -> (RuntimeConfig, ProfileRoutingPolicy, CredentialProfileId) {
    let profile = CredentialProfileId::new(format!("fixture-{provider}")).unwrap();
    let mut cfg = RuntimeConfig::new(StatePaths {
        state_dir: temp.path().join("state"),
        diagnostics_dir: temp.path().join("errors"),
    });
    cfg.credentials.push(CredentialBinding {
        profile: profile.clone(),
        provider,
        source,
    });
    let policy = ProfileRoutingPolicy {
        name: ProfileName::new(provider.as_str()).unwrap(),
        mode: RoutingMode::Single(provider),
        allowed: [provider].into(),
        bindings: [(provider, profile.clone())].into(),
        aliases: BTreeMap::new(),
        reasoning: ReasoningPortability::Off,
        images: ImagePruning::Off,
    };
    (cfg, policy, profile)
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
}

fn request(
    client: &reqwest::Client,
    proxy: &ProxyHandle,
    key: &IngressKey,
    path: &str,
) -> reqwest::RequestBuilder {
    client
        .post(format!("http://{}{path}", proxy.addr()))
        .header(crate::INGRESS_HEADER, key.expose_secret())
}

async fn run_mock(app: Router, prefix: &str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(crate::DEFAULT_LISTEN_ADDR).await.unwrap();
    let endpoint = format!("http://{}{prefix}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (endpoint, task)
}

#[tokio::test]
async fn claude_relay_can_deliver_first_event_and_never_rewrites_request_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let (cfg, policy, _) = fixture(&temp, ProviderId::Claude, CredentialSource::ClaudeClient);
    let runtime = ProxyRuntime::new(cfg)
        .unwrap()
        .with_claude_models([PublicModelId::new("claude-opus-fixture").unwrap()])
        .unwrap();
    let (seen_tx, mut seen) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/v1/messages",
        post(
            move |uri: http::Uri, headers: http::HeaderMap, bytes: Bytes| {
                let seen_tx = seen_tx.clone();
                async move {
                    seen_tx.send((uri, headers, bytes)).unwrap();
                    let lead = Bytes::from_static(b"event: ping\ndata: {\"type\":\"ping\"}\n\n");
                    let body = Body::from_stream(
                        stream::once(async move { Ok::<_, Infallible>(lead) })
                            .chain(stream::pending::<Result<Bytes, Infallible>>()),
                    );
                    ([(http::header::CONTENT_TYPE, "text/event-stream")], body).into_response()
                }
            },
        ),
    );
    let (endpoint, upstream) = run_mock(app, "").await;
    let key = IngressKey::generate().unwrap();
    let mut proxy = runtime
        .start_with_endpoint(ProxyConfig::new(policy, key.clone()), Some(endpoint))
        .await
        .unwrap();
    let client = http();
    assert_eq!(
        proxy.catalog().resolve("@claude/main").unwrap().upstream_id,
        "claude-opus-fixture"
    );
    let raw = br#"{"stream":true, "messages": [{"role":"user", "content":"hello"}], "model": "claude-opus-fixture"}"#;
    let mut reply = request(&client, &proxy, &key, "/v1/messages?beta=a%2Fb")
        .header("authorization", format!("Bearer {DUMMY}"))
        .header("content-type", "application/json")
        .header("anthropic-beta", "fixture-beta")
        .header("cookie", "fixture-cookie")
        .body(raw.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    assert!(
        reply
            .chunk()
            .await
            .unwrap()
            .unwrap()
            .as_ref()
            .starts_with(b"event: ping")
    );
    let (uri, headers, body) = seen.recv().await.unwrap();
    assert_eq!(uri.query(), Some("beta=a%2Fb"));
    assert_eq!(body.as_ref(), raw);
    assert_eq!(headers["anthropic-beta"], "fixture-beta");
    assert!(!headers.contains_key(crate::INGRESS_HEADER));
    assert!(!headers.contains_key("cookie"));
    let wrong = request(&client, &proxy, &key, "/v1/messages")
        .header("authorization", format!("Bearer {DUMMY}"))
        .body("{\"model\":\"claude-unlisted\",\"model\":\"claude-opus-fixture\"}")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 400);
    assert!(seen.try_recv().is_err());
    assert!(proxy.shutdown(Duration::ZERO).await.unwrap().forced);
    upstream.abort();
}

#[tokio::test]
async fn claude_gateway_relays_unlisted_ids_only_without_an_explicit_allowlist() {
    let temp = tempfile::tempdir().unwrap();
    let (cfg, policy, profile) = fixture(&temp, ProviderId::Claude, CredentialSource::ClaudeClient);
    let runtime = ProxyRuntime::new(cfg).unwrap();
    let restricted = runtime
        .clone()
        .with_claude_models(["claude-opus-5-5".parse().unwrap()])
        .unwrap();
    let app = Router::new().route(
        "/v1/messages",
        post(|body: axum::Json<Value>| async move { body }),
    );
    let (endpoint, upstream) = run_mock(app, "").await;
    let client = http();
    let key = IngressKey::generate().unwrap();
    let model = "claude-opus-9-9";

    for (runtime, allowed) in [(runtime, true), (restricted, false)] {
        let mut proxy = runtime
            .start_with_endpoint(
                ProxyConfig::new(policy.clone(), key.clone()),
                Some(endpoint.clone()),
            )
            .await
            .unwrap();
        let snapshot = proxy.catalog();
        assert_eq!(
            snapshot.resolve(model),
            Err(crate::ResolveError::UnknownModel)
        );
        if allowed {
            let entry = snapshot.resolve_effective(model).unwrap();
            assert!(matches!(entry, std::borrow::Cow::Owned(_)));
            assert_eq!(entry.upstream_id, model);
            assert_eq!(entry.credential_profile, profile);
            assert_eq!(entry.availability, ModelAvailability::PlanNotVerified);
            assert_eq!(entry.capabilities, crate::ModelCapabilities::default());
        } else {
            assert_eq!(
                snapshot.resolve_effective(model),
                Err(crate::ResolveError::UnknownModel)
            );
        }
        for id in ["glm:glm-9.9", "openai:gpt-9.9", "claude-../invalid"] {
            assert_eq!(
                snapshot.resolve_effective(id),
                Err(crate::ResolveError::UnknownModel)
            );
        }
        let send = |id: &str| {
            request(&client, &proxy, &key, "/v1/messages")
                .header("authorization", format!("Bearer {DUMMY}"))
                .json(&json!({"model":id, "messages":[{"role":"user","content":"fixture"}]}))
                .send()
        };
        let result = send(model).await.unwrap();
        assert_eq!(result.status(), if allowed { 200 } else { 404 });
        if allowed {
            assert_eq!(result.json::<Value>().await.unwrap()["model"], model);
            for alias in ["fable", "@claude/fable"] {
                assert_eq!(send(alias).await.unwrap().status(), 400);
            }
        }
        proxy.shutdown(Duration::from_secs(1)).await.unwrap();
    }
    upstream.abort();
}

#[tokio::test]
async fn glm_gateway_keeps_auth_separate_and_normalizes_stream_error() {
    let temp = tempfile::tempdir().unwrap();
    let (cfg, policy, _) = fixture(
        &temp,
        ProviderId::Glm,
        CredentialSource::EphemeralGlm {
            key: Some(SecretString::from(DUMMY)),
        },
    );
    let runtime = ProxyRuntime::new(cfg).unwrap();
    let spec = runtime
        .prepare_glm_direct(&policy, "@glm/main")
        .await
        .unwrap();
    assert_eq!(spec.model.upstream_id, "glm-5.4");
    assert!(spec.expose_bearer() == DUMMY);
    assert!(!format!("{spec:?}").contains(DUMMY));
    assert_eq!(spec.endpoint, GLM_ENDPOINT);
    assert!(
        spec.system_prompt_append
            .unwrap()
            .contains("select:<ToolName>")
    );
    assert!(spec.disabled_tools.contains(&"Artifact"));
    let report = runtime.diagnose(&policy).await.unwrap();
    assert_eq!(report.glm_capability_table_version, Some(1));
    assert!(!format!("{report:?}").contains(DUMMY));
    assert!(
        report
            .issues
            .iter()
            .any(|entry| entry.code == "glm_coding_plan_terms_unverified")
    );

    let (seen_tx, mut seen) = mpsc::unbounded_channel();
    let app = Router::new().route("/api/anthropic/v1/messages",post(move |headers:http::HeaderMap, bytes:Bytes| {
        let seen_tx = seen_tx.clone();
        async move {
            seen_tx.send((headers,serde_json::from_slice::<Value>(&bytes).unwrap())).unwrap();
            let pieces = [Bytes::from_static(b"event: ping\r\n"), Bytes::from_static(b"data: {\"type\":\"ping\"}\r\n\r\n"),
                Bytes::from_static(b"event: error\ndata: {\"type\":\"error\",\"message\":\"fixture-upstream-private\"}\n\n")];
            let body = Body::from_stream(stream::iter(pieces.map(Ok::<_,Infallible>)));
            ([(http::header::CONTENT_TYPE,"text/event-stream")],body).into_response()
        }
    }));
    let (endpoint, upstream) = run_mock(app, "/api/anthropic").await;
    let key = IngressKey::generate().unwrap();
    let mut proxy = runtime
        .start_with_endpoint(ProxyConfig::new(policy, key.clone()), Some(endpoint))
        .await
        .unwrap();
    let client = http();
    let req = json!({"model":"glm:glm-5.4", "stream":true, "messages":[{"role":"user","content":"test"}],
        "tools":[{"name":"ToolSearch"},{"name":"FixtureTool","defer_loading":true},{"name":"Artifact"}],"output_config":{"effort":"high"}});
    let estimate = request(&client, &proxy, &key, "/v1/messages/count_tokens")
        .json(&req)
        .send()
        .await
        .unwrap();
    assert_eq!(estimate.headers()["x-ccport-token-count"], "estimated");
    assert!(seen.try_recv().is_err());
    let mut bad = req.clone();
    bad["output_config"]["effort"] = json!("xhigh");
    assert_eq!(
        request(&client, &proxy, &key, "/v1/messages")
            .json(&bad)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert!(seen.try_recv().is_err());
    let result = request(&client, &proxy, &key, "/v1/messages")
        .header("authorization", "Bearer fixture-claude")
        .header("x-api-key", "fixture-other")
        .header("anthropic-beta", "fixture-context")
        .header("cookie", "fixture-cookie")
        .json(&req)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(result.contains("event: ping"));
    assert!(result.contains("event: error"));
    assert!(!result.contains("fixture-upstream-private"));
    let (headers, payload) = seen.recv().await.unwrap();
    assert!(headers["authorization"].as_bytes() == format!("Bearer {DUMMY}").as_bytes());
    for header in [
        "x-api-key",
        "anthropic-beta",
        "cookie",
        crate::INGRESS_HEADER,
    ] {
        assert!(!headers.contains_key(header));
    }
    assert_eq!(payload["model"], "glm-5.4");
    assert!(
        !payload["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "Artifact")
    );
    assert!(payload["system"].to_string().contains("select:<ToolName>"));
    proxy.shutdown(Duration::from_secs(1)).await.unwrap();
    upstream.abort();
}

#[tokio::test]
async fn unlisted_glm_routes_use_conservative_capabilities() {
    use crate::{CapabilitySupport, EffortCapabilities, ResolveError};

    let temp = tempfile::tempdir().unwrap();
    let (cfg, policy, profile) = fixture(
        &temp,
        ProviderId::Glm,
        CredentialSource::EphemeralGlm {
            key: Some(SecretString::from(DUMMY)),
        },
    );
    let runtime = ProxyRuntime::new(cfg).unwrap();
    let model = "glm:glm-9.9";
    let spec = runtime.prepare_glm_direct(&policy, model).await.unwrap();
    assert_eq!(spec.model.upstream_id, "glm-9.9");
    assert_eq!(spec.model.credential_profile, profile);
    let capabilities = &spec.model.capabilities;
    assert_eq!(capabilities.effort, EffortCapabilities::Unknown);
    assert_eq!(capabilities.max_context_tokens, None);
    assert_eq!(capabilities.media.images, CapabilitySupport::Unknown);
    assert_eq!(capabilities.media.documents, CapabilitySupport::Unsupported);
    assert_eq!(
        capabilities.native_count_tokens,
        CapabilitySupport::Unsupported
    );
    assert_eq!(capabilities.artifact_tools, CapabilitySupport::Unsupported);

    let app = Router::new().route(
        "/api/anthropic/v1/messages",
        post(|body: axum::Json<Value>| async move { body }),
    );
    let (endpoint, upstream) = run_mock(app, "/api/anthropic").await;
    let key = IngressKey::generate().unwrap();
    let mut proxy = runtime
        .start_with_endpoint(ProxyConfig::new(policy, key.clone()), Some(endpoint))
        .await
        .unwrap();
    let snapshot = proxy.catalog();
    assert_eq!(snapshot.resolve(model), Err(ResolveError::UnknownModel));
    assert_eq!(*snapshot.resolve_effective(model).unwrap(), spec.model);
    for id in [
        "glm:not-glm",
        "glm:glm-5.2-highspeed",
        "glm:glm-5.2-HIGHSPEED",
        "claude-opus-9-9",
    ] {
        assert_eq!(
            snapshot.resolve_effective(id),
            Err(ResolveError::UnknownModel)
        );
    }

    let client = http();
    let body = json!({"model": model, "messages":[{"role":"user","content":"fixture"}]});
    let count = request(&client, &proxy, &key, "/v1/messages/count_tokens")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(count.status(), 200);
    assert_eq!(count.headers()["x-ccport-token-count"], "estimated");
    assert!(
        count.json::<Value>().await.unwrap()["input_tokens"]
            .as_u64()
            .unwrap()
            > 0
    );
    let result = request(&client, &proxy, &key, "/v1/messages")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 200);
    assert_eq!(result.json::<Value>().await.unwrap()["model"], "glm-9.9");
    let document = json!({"model": model, "messages":[{"role":"user","content":[
        {"type":"document", "source":{"type":"text", "media_type":"text/plain", "data":"fixture"}}
    ]}]});
    let rejected = request(&client, &proxy, &key, "/v1/messages")
        .json(&document)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), 400);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["error"]["code"],
        "unsupported_capability"
    );
    proxy.shutdown(Duration::from_secs(1)).await.unwrap();
    upstream.abort();
}

struct NoEvents;
impl AuthObserver for NoEvents {
    fn on_event(&self, _: AuthEvent) {
        panic!("Local GLM registration must not emit authentication events");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_credential_format_stays_byte_identical() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let temp = tempfile::tempdir().unwrap();
    let glm_file = temp.path().join("fixture-opencode.json");
    let glm_bytes = br#"{"zai-coding-plan": {"type": "api", "key": "unit-test-placeholder"}}"#;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&glm_file)
        .unwrap()
        .write_all(glm_bytes)
        .unwrap();
    let (cfg, glm_policy, glm_profile) = fixture(
        &temp,
        ProviderId::Glm,
        CredentialSource::OpenCodeGlmReadOnly {
            auth_file: glm_file.clone(),
        },
    );
    let runtime = ProxyRuntime::new(cfg).unwrap();
    assert_eq!(
        runtime.auth_status(&glm_profile).await.unwrap().state,
        CredentialState::Usable
    );
    assert_eq!(
        runtime
            .auth_logout(&glm_profile, LogoutOptions::default())
            .await
            .unwrap_err()
            .kind(),
        crate::ProxyErrorKind::ReadOnly
    );
    assert_eq!(
        runtime
            .auth_login(
                &glm_profile,
                AuthAction::GlmApiKey(SecretString::from(DUMMY)),
                Arc::new(NoEvents),
                ShutdownSignal::new()
            )
            .await
            .unwrap_err()
            .kind(),
        crate::ProxyErrorKind::ReadOnly
    );
    assert!(
        runtime
            .prepare_glm_direct(&glm_policy, "@glm/main")
            .await
            .is_ok()
    );
    assert_eq!(std::fs::read(glm_file).unwrap(), glm_bytes.as_slice());
    assert!(!temp.path().join("state").exists());
}

#[tokio::test]
async fn owned_glm_auth_round_trips_without_exposing_secrets_and_direct_rejects_mixed() {
    let temp = tempfile::tempdir().unwrap();
    let (mut cfg, mut policy, profile) = fixture(
        &temp,
        ProviderId::Glm,
        CredentialSource::Owned {
            backend: OwnedBackend::File,
        },
    );
    let other = CredentialProfileId::new("fixture-claude").unwrap();
    cfg.credentials.push(CredentialBinding {
        profile: other.clone(),
        provider: ProviderId::Claude,
        source: CredentialSource::ClaudeClient,
    });
    let runtime = ProxyRuntime::new(cfg).unwrap();
    let status = runtime
        .auth_login(
            &profile,
            AuthAction::GlmApiKey(SecretString::from(DUMMY)),
            Arc::new(NoEvents),
            ShutdownSignal::new(),
        )
        .await
        .unwrap();
    assert_eq!(status.state, CredentialState::Usable);
    assert!(!format!("{status:?}").contains(DUMMY));
    let preview = runtime
        .catalog(&ResolveOptions {
            routing: policy.clone(),
        })
        .await
        .unwrap();
    assert_eq!(
        preview.resolve_effective("glm:glm-5.2-highspeed"),
        Err(crate::ResolveError::UnknownModel)
    );
    policy.aliases.insert(
        "glm-plan-highspeed".into(),
        PublicModelId::new("glm:glm-5.2-highspeed").unwrap(),
    );
    assert!(
        runtime
            .catalog(&ResolveOptions {
                routing: policy.clone()
            })
            .await
            .unwrap()
            .resolve_effective("glm:glm-5.2-highspeed")
            .is_ok_and(|entry| matches!(entry, std::borrow::Cow::Borrowed(_)))
    );
    assert!(
        runtime
            .auth_logout(&profile, LogoutOptions::default())
            .await
            .unwrap()
            .local_session_cleared
    );
    assert_eq!(
        runtime.auth_status(&profile).await.unwrap().state,
        CredentialState::Missing
    );
    assert!(
        runtime
            .prepare_glm_direct(&policy, "@glm/main")
            .await
            .is_err()
    );
    policy.mode = RoutingMode::Mixed;
    policy.allowed.insert(ProviderId::Claude);
    policy.bindings.insert(ProviderId::Claude, other);
    assert!(
        runtime
            .catalog(&ResolveOptions {
                routing: policy.clone()
            })
            .await
            .is_ok()
    );
    assert_eq!(
        runtime
            .prepare_glm_direct(&policy, "@glm/main")
            .await
            .unwrap_err()
            .kind(),
        crate::ProxyErrorKind::InvalidConfiguration
    );
    let mut handle = runtime
        .start(ProxyConfig::new(policy, IngressKey::generate().unwrap()))
        .await
        .unwrap();
    handle.shutdown(Duration::from_secs(1)).await.unwrap();
}
