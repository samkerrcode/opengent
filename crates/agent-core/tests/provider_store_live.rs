//! Opt-in: exercises ProviderStore -> adapter -> RunCoordinator against a running
//! OpenAI-compatible server (e.g. `node scripts/dev/mock-openai-server.mjs`).
//! Set OPENGENT_TEST_OPENAI_BASE_URL (and optionally OPENGENT_TEST_OPENAI_MODEL) and run with --ignored.
//! The Gemini test needs OPENGENT_TEST_GEMINI_API_KEY (Google AI Studio); the OpenAI
//! (Responses API) test needs OPENGENT_TEST_OPENAI_API_KEY.

use std::sync::Arc;

use agent_core::agent::{context, RunCoordinator, RunRequest};
use agent_core::config::resolve_data_root;
use agent_core::domain::{ContentBlock, Message, Role, RunEventPayload, StopReason, Usage};
use agent_core::providers::anthropic::{self, AnthropicConfig, AnthropicProvider};
use agent_core::providers::capabilities::ImageSupport;
use agent_core::providers::openai::{self, OpenAiConfig, OpenAiProvider};
use agent_core::providers::registry::{ProviderInput, ProviderKind, ProviderStore, TlsMode};
use agent_core::providers::xai::{self, XAiConfig, XAiProvider};
use agent_core::providers::{CompletionRequest, ModelProvider, ProviderEvent, ToolSpec};
use agent_core::secrets::MemorySecretStore;
use tokio::sync::mpsc;

#[tokio::test]
#[ignore = "requires a live OpenAI-compatible server"]
async fn store_builds_provider_and_run_completes() {
    let Ok(base_url) = std::env::var("OPENGENT_TEST_OPENAI_BASE_URL") else {
        eprintln!("OPENGENT_TEST_OPENAI_BASE_URL not set; skipping");
        return;
    };
    let tmp = std::env::temp_dir().join(format!("opengent-live-{}", uuid::Uuid::new_v4()));
    let root = resolve_data_root(Some(&tmp)).unwrap();
    let store = ProviderStore::load(
        &root,
        Arc::new(MemorySecretStore::default()),
        agent_core::http::client().unwrap(),
    )
    .unwrap();
    let saved = store
        .save(ProviderInput {
            id: None,
            name: "live".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url,
            default_model: std::env::var("OPENGENT_TEST_OPENAI_MODEL").ok(),
            api_key: std::env::var("OPENGENT_TEST_OPENAI_KEY").ok(),
            include_usage: true,
            context_window: None,
            model_context_windows: std::collections::HashMap::new(),
            tls_mode: TlsMode::System,
            tls_ca_pem: None,
            image_support: ImageSupport::Auto,
            hidden_models: Vec::new(),
        })
        .unwrap();

    let models = store.discover_models(&saved.id).await.unwrap();
    let model = saved
        .default_model
        .clone()
        .or_else(|| models.first().cloned())
        .expect("a model");
    eprintln!("models: {models:?}; using {model}");

    let provider = store.build(&saved.id).unwrap();
    let history = vec![Message::text(
        Role::User,
        "Say hello in one short sentence.",
    )];
    let compiled = context::compile(
        &model,
        &history,
        None,
        None,
        &Default::default(),
        false,
        &Default::default(),
        &Default::default(),
        &Default::default(),
    );
    let coord = RunCoordinator::new(1, tokio::runtime::Handle::current());
    let (tx, mut rx) = mpsc::unbounded_channel();
    coord
        .start(
            RunRequest {
                chat_id: Default::default(),
                provider,
                completion: compiled.request,
                tools: None,
                notices: vec![],
                fallback: None,
                max_tool_steps: 25,
                asks: None,
                time_limit: None,
            },
            tx,
        )
        .unwrap();

    let mut text = String::new();
    let mut last = None;
    while let Some(ev) = rx.recv().await {
        if let RunEventPayload::TextDelta { text: t } = &ev.payload {
            text.push_str(t);
        }
        last = Some(ev.payload);
    }
    eprintln!("reply: {text}");
    assert!(
        matches!(last, Some(RunEventPayload::Completed { .. })),
        "last event: {last:?}"
    );
    assert!(!text.trim().is_empty());
    std::fs::remove_dir_all(tmp).ok();
}

/// Drains one stream into the blocks the coordinator would store, in stream order.
async fn stream_blocks(
    provider: &dyn agent_core::providers::ModelProvider,
    request: &agent_core::providers::CompletionRequest,
) -> (Vec<ContentBlock>, Option<StopReason>) {
    let (blocks, _, done) = drain(provider, request).await;
    (blocks, done)
}

/// The blocks of one reply and the token counts reported with it.
async fn stream_usage(
    provider: &dyn ModelProvider,
    request: &CompletionRequest,
) -> (Vec<ContentBlock>, Usage) {
    let (blocks, usage, done) = drain(provider, request).await;
    assert_eq!(done, Some(StopReason::EndTurn));
    (blocks, usage)
}

async fn drain(
    provider: &dyn ModelProvider,
    request: &CompletionRequest,
) -> (Vec<ContentBlock>, Usage, Option<StopReason>) {
    let mut rx = provider
        .stream(request, tokio_util::sync::CancellationToken::new())
        .unwrap();
    let (mut blocks, mut usage, mut done) = (Vec::new(), Usage::default(), None);
    while let Some(ev) = rx.recv().await {
        match ev {
            ProviderEvent::TextDelta(t) => match blocks.last_mut() {
                Some(ContentBlock::Text { text }) => text.push_str(&t),
                _ => blocks.push(ContentBlock::Text { text: t }),
            },
            ProviderEvent::Opaque { provider, data } => blocks.push(ContentBlock::ProviderOpaque {
                provider: provider.into(),
                data,
            }),
            ProviderEvent::ToolCall {
                id,
                name,
                arguments,
            } => blocks.push(ContentBlock::ToolCall {
                id,
                name,
                arguments: serde_json::from_str(&arguments).unwrap_or_default(),
                server: None,
                tool: None,
            }),
            ProviderEvent::Usage(u) => usage = u,
            ProviderEvent::Done(r) => done = Some(r),
            ProviderEvent::Error(e) => panic!("provider error: {e}"),
            _ => {}
        }
    }
    (blocks, usage, done)
}

/// `OPENGENT_TEST_GEMINI_API_KEY=… cargo test -p agent-core -- --ignored gemini`
/// (optional `OPENGENT_TEST_GEMINI_MODEL`, default `gemini-flash-latest`, and
/// `OPENGENT_TEST_GEMINI_BASE_URL`, e.g. `http://localhost:8789/v1` for the mock server).
#[tokio::test]
#[ignore = "requires a Google AI Studio API key"]
async fn gemini_lists_models_and_completes_a_tool_round_trip() {
    let Ok(key) = std::env::var("OPENGENT_TEST_GEMINI_API_KEY") else {
        eprintln!("OPENGENT_TEST_GEMINI_API_KEY not set; skipping");
        return;
    };
    tool_round_trip(
        ProviderKind::GoogleGemini,
        key,
        std::env::var("OPENGENT_TEST_GEMINI_BASE_URL").unwrap_or_default(),
        std::env::var("OPENGENT_TEST_GEMINI_MODEL")
            .unwrap_or_else(|_| "gemini-flash-latest".into()),
    )
    .await;
}

/// `OPENGENT_TEST_OPENAI_API_KEY=… cargo test -p agent-core -- --ignored openai_lists`
/// (optional `OPENGENT_TEST_OPENAI_MODEL`, default `gpt-5-mini`, and
/// `OPENGENT_TEST_OPENAI_RESPONSES_BASE_URL`, e.g. `http://localhost:8787/v1` for
/// `mock-openai-server.mjs` with model `mock-reasoning`).
#[tokio::test]
#[ignore = "requires an OpenAI API key"]
async fn openai_lists_models_and_completes_a_tool_round_trip() {
    let Ok(key) = std::env::var("OPENGENT_TEST_OPENAI_API_KEY") else {
        eprintln!("OPENGENT_TEST_OPENAI_API_KEY not set; skipping");
        return;
    };
    tool_round_trip(
        ProviderKind::OpenAi,
        key,
        std::env::var("OPENGENT_TEST_OPENAI_RESPONSES_BASE_URL").unwrap_or_default(),
        std::env::var("OPENGENT_TEST_OPENAI_MODEL").unwrap_or_else(|_| "gpt-5-mini".into()),
    )
    .await;
}

/// `OPENGENT_TEST_XAI_API_KEY=… cargo test -p agent-core -- --ignored xai`
/// (optional `OPENGENT_TEST_XAI_MODEL`, default `grok-4.7`, and
/// `OPENGENT_TEST_XAI_BASE_URL`, e.g. `http://localhost:8787/v1` for
/// `mock-openai-server.mjs` with model `mock-reasoning` — xAI speaks the same
/// Responses protocol the mock validates).
#[tokio::test]
#[ignore = "requires an xAI API key"]
async fn xai_lists_models_and_completes_a_tool_round_trip() {
    let Ok(key) = std::env::var("OPENGENT_TEST_XAI_API_KEY") else {
        eprintln!("OPENGENT_TEST_XAI_API_KEY not set; skipping");
        return;
    };
    tool_round_trip(
        ProviderKind::XAi,
        key,
        std::env::var("OPENGENT_TEST_XAI_BASE_URL").unwrap_or_default(),
        std::env::var("OPENGENT_TEST_XAI_MODEL").unwrap_or_else(|_| "grok-4.7".into()),
    )
    .await;
}

/// A chat's later requests read its earlier ones from OpenAI's cache. Same variables as the
/// tool round trip above; the default model is one that is sent a `prompt_cache_key`.
#[tokio::test]
#[ignore = "requires an OpenAI API key"]
async fn openai_caches_a_chat() {
    let Ok(key) = std::env::var("OPENGENT_TEST_OPENAI_API_KEY") else {
        eprintln!("OPENGENT_TEST_OPENAI_API_KEY not set; skipping");
        return;
    };
    let base_url = std::env::var("OPENGENT_TEST_OPENAI_RESPONSES_BASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| openai::DEFAULT_BASE_URL.into());
    let mut config = OpenAiConfig::new("live", base_url);
    config.api_key = Some(key);
    let model = std::env::var("OPENGENT_TEST_OPENAI_MODEL").unwrap_or_else(|_| "gpt-5-mini".into());
    let provider = OpenAiProvider::new(config, agent_core::http::client().unwrap());
    reads_its_own_cache(&provider, model).await;
}

/// The same for xAI, with the variables of its tool round trip.
#[tokio::test]
#[ignore = "requires an xAI API key"]
async fn xai_caches_a_chat() {
    let Ok(key) = std::env::var("OPENGENT_TEST_XAI_API_KEY") else {
        eprintln!("OPENGENT_TEST_XAI_API_KEY not set; skipping");
        return;
    };
    let base_url = std::env::var("OPENGENT_TEST_XAI_BASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| xai::DEFAULT_BASE_URL.into());
    let mut config = XAiConfig::new("live", base_url);
    config.api_key = Some(key);
    let model = std::env::var("OPENGENT_TEST_XAI_MODEL").unwrap_or_else(|_| "grok-4.7".into());
    let provider = XAiProvider::new(config, agent_core::http::client().unwrap());
    reads_its_own_cache(&provider, model).await;
}

/// Grows a chat by a few short turns after one long message, and expects a later one to read
/// most of its prompt from the cache. Neither vendor promises a hit, hence not only the second.
async fn reads_its_own_cache(provider: &dyn ModelProvider, model: String) {
    let numbers: String = (0..6_000).map(|n| format!("{n},")).collect();
    let mut request = CompletionRequest {
        model,
        // New every time, so the first turn never reads.
        system: Some(format!("Session {}. Be brief.", uuid::Uuid::new_v4())),
        messages: vec![Message::text(
            Role::User,
            format!("Ignore this list: {numbers}\n\nSay hello."),
        )],
        max_output_tokens: Some(4_000),
        tools: Vec::new(),
        cache_key: Some(uuid::Uuid::new_v4().to_string()),
    };
    for turn in 1..=4 {
        let (blocks, usage) = stream_usage(provider, &request).await;
        eprintln!("turn {turn}: {usage:?}");
        let read = usage.cache_read_tokens.expect("cached tokens are reported");
        let prompt = usage.input_tokens.expect("input tokens are reported");
        assert!(read <= prompt);
        // The vendor's own hidden prompt may be cached already, the chat can't be.
        let hit = read > prompt / 2;
        assert!(turn > 1 || !hit, "nothing was sent before");
        if hit {
            return;
        }
        request.messages.push(Message {
            role: Role::Assistant,
            blocks,
        });
        request
            .messages
            .push(Message::text(Role::User, "Say it again."));
    }
    panic!("no turn read the chat from the cache");
}

/// `OPENGENT_TEST_ANTHROPIC_API_KEY=… cargo test -p agent-core -- --ignored anthropic`
/// (optional `OPENGENT_TEST_ANTHROPIC_MODEL`, default `claude-haiku-5-5`, and
/// `OPENGENT_TEST_ANTHROPIC_BASE_URL`, e.g. `http://localhost:8790/v1` for
/// `mock-anthropic-server.mjs` with model `mock-claude-thinking`).
#[tokio::test]
#[ignore = "requires an Anthropic API key"]
async fn anthropic_lists_models_and_completes_a_tool_round_trip() {
    let Ok(key) = std::env::var("OPENGENT_TEST_ANTHROPIC_API_KEY") else {
        eprintln!("OPENGENT_TEST_ANTHROPIC_API_KEY not set; skipping");
        return;
    };
    tool_round_trip(
        ProviderKind::Anthropic,
        key,
        std::env::var("OPENGENT_TEST_ANTHROPIC_BASE_URL").unwrap_or_default(),
        std::env::var("OPENGENT_TEST_ANTHROPIC_MODEL")
            .unwrap_or_else(|_| "claude-haiku-5-5".into()),
    )
    .await;
}

/// A second turn reads the first one's conversation from the cache, not just the system prompt,
/// and the first one's thinking is replayed without being dropped. Same variables as the test
/// above; the default model binds thinking to the conversation. Sends the second request itself,
/// because the adapter only logs what was dropped. Each way of marking the conversation gets a
/// session of its own, so neither can read what the other wrote.
#[tokio::test]
#[ignore = "requires an Anthropic API key"]
async fn anthropic_caches_the_prompt_and_keeps_replayed_thinking() {
    let Ok(key) = std::env::var("OPENGENT_TEST_ANTHROPIC_API_KEY") else {
        eprintln!("OPENGENT_TEST_ANTHROPIC_API_KEY not set; skipping");
        return;
    };
    let base_url = std::env::var("OPENGENT_TEST_ANTHROPIC_BASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| anthropic::DEFAULT_BASE_URL.into());
    let model = std::env::var("OPENGENT_TEST_ANTHROPIC_MODEL")
        .unwrap_or_else(|_| "claude-haiku-5-5".into());
    let http = agent_core::http::client().unwrap();
    let mut config = AnthropicConfig::new("live", base_url.clone());
    config.api_key = Some(key.clone());
    let provider = AnthropicProvider::new(config, http.clone());

    let rules: String = (0..200)
        .map(|n| format!("Rule {n}: answer question {n} briefly and correctly.\n"))
        .collect();
    // Over twice the system prompt, so reading only that is far less than half of the prompt.
    let numbers: String = (0..6_000).map(|n| format!("{n},")).collect();

    for automatic in [true, false] {
        // New every time, so the first turn never reads.
        let session = uuid::Uuid::new_v4();
        let mut request = CompletionRequest {
            model: model.clone(),
            system: Some(format!("Session {session}.\n{rules}")),
            messages: vec![Message::text(
                Role::User,
                format!(
                    "Ignore this list: {numbers}\n\nThink it through step by step: how many primes \
                     are there between 100 and 200, and what is their sum?"
                ),
            )],
            max_output_tokens: Some(16_000),
            tools: Vec::new(),
            cache_key: None,
        };
        let (blocks, done) = stream_blocks(&provider, &request).await;
        assert_eq!(done, Some(StopReason::EndTurn));
        assert!(
            blocks
                .iter()
                .any(|b| matches!(b, ContentBlock::ProviderOpaque { .. })),
            "the model didn't think, so there is nothing to replay: {blocks:?}"
        );
        request.messages.push(Message {
            role: Role::Assistant,
            blocks,
        });
        request
            .messages
            .push(Message::text(Role::User, "And between 200 and 210?"));

        let body = AnthropicProvider::build_body(&request, automatic);
        let response = http
            .post(format!("{base_url}/messages"))
            .header("x-api-key", &key)
            .header("anthropic-version", anthropic::API_VERSION)
            .header("anthropic-beta", anthropic::BETA_FLAGS)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{status}: {text}");
        let start = text
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str::<serde_json::Value>(d).ok())
            .find(|v| v["type"] == "message_start")
            .expect("message_start");
        let message = &start["message"];
        let usage = &message["usage"];
        eprintln!("automatic {automatic}: {usage}");
        let count = |field: &str| usage[field].as_u64().unwrap_or(0);
        let read = count("cache_read_input_tokens");
        let prompt = read + count("cache_creation_input_tokens") + count("input_tokens");
        assert!(
            read > prompt / 2,
            "automatic {automatic}: the conversation wasn't read from the cache: {usage}"
        );
        assert_eq!(
            message["input_transformations"],
            serde_json::json!([]),
            "replayed thinking was dropped"
        );
    }
}

/// Store → discovery → a tool call → replay of the stored turn (with its provider state)
/// → a final text answer. An empty `base_url` uses the kind's default endpoint.
async fn tool_round_trip(kind: ProviderKind, key: String, base_url: String, model: String) {
    let tmp = std::env::temp_dir().join(format!("opengent-live-{}", uuid::Uuid::new_v4()));
    let root = resolve_data_root(Some(&tmp)).unwrap();
    let store = ProviderStore::load(
        &root,
        Arc::new(MemorySecretStore::default()),
        agent_core::http::client().unwrap(),
    )
    .unwrap();
    let saved = store
        .save(ProviderInput {
            id: None,
            name: kind.label().into(),
            kind,
            base_url,
            default_model: None,
            api_key: Some(key),
            include_usage: false,
            context_window: None,
            model_context_windows: std::collections::HashMap::new(),
            tls_mode: TlsMode::System,
            tls_ca_pem: None,
            image_support: ImageSupport::Auto,
            hidden_models: Vec::new(),
        })
        .unwrap();
    let models = store.discover_models(&saved.id).await.unwrap();
    eprintln!("models: {models:?}");
    assert!(!models.is_empty());

    let provider = store.build(&saved.id).unwrap();
    let tools = vec![ToolSpec {
        name: "weather__get".into(),
        description: "Current weather for a city.".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"]
        }),
    }];
    let mut history = vec![Message::text(
        Role::User,
        "What's the weather in Paris? Please use tool weather__get.",
    )];
    let request = |messages: Vec<Message>| CompletionRequest {
        model: model.clone(),
        system: Some("You are a helpful assistant.".into()),
        messages,
        max_output_tokens: None,
        tools: tools.clone(),
        cache_key: None,
    };
    let (mut blocks, done) = stream_blocks(provider.as_ref(), &request(history.clone())).await;
    assert_eq!(done, Some(StopReason::ToolUse), "blocks: {blocks:?}");
    let ids: Vec<String> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolCall { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    for id in ids {
        blocks.push(ContentBlock::ToolResult {
            call_id: id,
            content: serde_json::json!([{ "type": "text", "text": "{\"temp_c\":18,\"sky\":\"clear\"}" }]),
            is_error: false,
            status: None,
        });
    }
    let stored = Message {
        role: Role::Assistant,
        blocks,
    };
    history.extend(context::render_turn(&stored, &Default::default(), false));
    let (reply, done) = stream_blocks(provider.as_ref(), &request(history)).await;
    eprintln!("reply: {reply:?}");
    assert_eq!(done, Some(StopReason::EndTurn));
    assert!(reply
        .iter()
        .any(|b| matches!(b, ContentBlock::Text { text } if !text.trim().is_empty())));
    std::fs::remove_dir_all(tmp).ok();
}
