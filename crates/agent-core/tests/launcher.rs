//! Drives `agent::launcher::launch` with no desktop host in the process: a temp data root,
//! an in-memory secret store, the simulated provider and a collecting sink.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_core::agent::launcher::{launch, RunParams, RunServices, RunStarted, MAX_PROMPT_CHARS};
use agent_core::agent::{RunCoordinator, RunSink};
use agent_core::agents::{AgentInput, AgentServerAccess, ModelRef};
use agent_core::artifacts::ArtifactPayload;
use agent_core::config::{product, resolve_data_root};
use agent_core::domain::ArtifactId;
use agent_core::domain::{
    ApprovalDecision, ApprovalDetails, ChatId, ContentBlock, Role, RunEvent, RunEventPayload,
    StopReason, ToolCallStatus, ToolPolicy,
};
use agent_core::mcp::{
    ChatToolOverrides, McpManager, McpServerInput, McpStore, McpTransport, PermissionScope,
    ScopePolicies,
};
use agent_core::native::{
    git, scoped_views, store_config, NativeTools, NativeToolsConfig, ARTIFACTS_SERVER_ID,
    NATIVE_SERVER_ID,
};
use agent_core::providers::capabilities::ImageSupport;
use agent_core::providers::registry::{
    ProviderInput, ProviderKind, ProviderStore, TlsMode, SIMULATED_PROVIDER_ID,
};
use agent_core::sandbox::{
    Confined, Launch, Network, NullBackend, Probe, Sandbox, SandboxBackend, SandboxPolicy,
};
use agent_core::secrets::{MemorySecretStore, SecretStore};
use agent_core::settings::SettingsStore;
use agent_core::storage::agents as agents_repo;
use agent_core::storage::artifacts as artifacts_repo;
use agent_core::storage::chats as repo;
use agent_core::storage::{AttachmentStore, Db, MessageStatus, StoredMessage};
use agent_core::Error;
use tokio::sync::Notify;

mod common;

const SIMULATED_MODEL: &str = "simulated-1";

struct Harness {
    services: RunServices,
    root: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn harness() -> Harness {
    harness_with(Sandbox::platform())
}

/// A harness whose `run_command` goes through `sandbox`.
fn harness_with(sandbox: Sandbox) -> Harness {
    let root = std::env::temp_dir().join(format!(
        "{}-launcher-{}",
        product().slug,
        uuid::Uuid::new_v4()
    ));
    let data_root = resolve_data_root(Some(&root)).unwrap();
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let runtime = tokio::runtime::Handle::current();
    let settings = SettingsStore::load(&data_root).unwrap();
    // Keeps the compiled request independent of the machine running the test.
    settings
        .update(&serde_json::json!({ "general": { "share_environment": false } }))
        .unwrap();
    let services = RunServices {
        db: Db::open(&data_root.database_path()).unwrap(),
        providers: Arc::new(
            ProviderStore::load(
                &data_root,
                secrets.clone(),
                agent_core::http::client().unwrap(),
            )
            .unwrap(),
        ),
        attachments: Arc::new(AttachmentStore::new(data_root.attachments_dir())),
        mcp: McpManager::new(
            McpStore::load(&data_root, secrets).unwrap(),
            agent_core::http::client().unwrap(),
            runtime.clone(),
            || {},
        ),
        coordinator: RunCoordinator::new(4, runtime),
        settings: Arc::new(settings),
        native: Arc::new(NativeTools::with_sandbox(&data_root, sandbox)),
    };
    Harness { services, root }
}

#[derive(Debug)]
enum Entry {
    Prepared(Box<RunStarted>),
    Event(RunEventPayload),
}

/// Records `on_prepared` and every event in arrival order.
#[derive(Clone, Default)]
struct Collector {
    log: Arc<Mutex<Vec<Entry>>>,
    done: Arc<Notify>,
}

impl RunSink for Collector {
    fn send(&self, event: RunEvent) -> bool {
        let terminal = event.payload.is_terminal();
        self.log.lock().unwrap().push(Entry::Event(event.payload));
        if terminal {
            self.done.notify_one();
        }
        true
    }
}

impl Collector {
    fn on_prepared(&self) -> impl FnOnce(&RunStarted) + Send + 'static {
        let log = self.log.clone();
        move |started| {
            log.lock()
                .unwrap()
                .push(Entry::Prepared(Box::new(started.clone())))
        }
    }

    async fn wait(&self) {
        tokio::time::timeout(Duration::from_secs(30), self.done.notified())
            .await
            .expect("run did not finish");
    }
}

fn simulated() -> Option<ModelRef> {
    Some(ModelRef {
        provider_id: SIMULATED_PROVIDER_ID.into(),
        model: SIMULATED_MODEL.into(),
    })
}

fn params(chat_id: ChatId, model: Option<ModelRef>, prompt: &str) -> RunParams {
    RunParams {
        chat_id,
        model,
        prompt: prompt.into(),
        attachment_ids: Vec::new(),
        replace_from: None,
        unattended: false,
        can_ask: true,
        time_limit: None,
    }
}

async fn messages(db: &Db, chat_id: ChatId) -> Vec<StoredMessage> {
    db.call(move |c| repo::list_messages(c, chat_id))
        .await
        .unwrap()
}

fn text_of(m: &StoredMessage) -> String {
    m.blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn run_is_prepared_before_streaming_and_recorded_complete() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let sink = Collector::default();

    let started = launch(
        &h.services,
        params(chat.id, simulated(), "  hello launcher  "),
        sink.clone(),
        sink.on_prepared(),
    )
    .await
    .unwrap();
    sink.wait().await;

    {
        let log = sink.log.lock().unwrap();
        match log.first() {
            Some(Entry::Prepared(p)) => assert_eq!(p.run_id, started.run_id),
            other => panic!("on_prepared must run before the first event, got {other:?}"),
        }
        assert!(log[1..].iter().all(|e| matches!(e, Entry::Event(_))));
        assert!(matches!(
            log.last(),
            Some(Entry::Event(RunEventPayload::Completed { .. }))
        ));
    }
    assert_eq!(started.assistant_message.status, MessageStatus::Streaming);
    assert_eq!(started.assistant_message.run_id, Some(started.run_id));
    assert_eq!(started.chat.id, chat.id);

    // The final write is queued on the database worker before the terminal event, so a
    // read submitted after it sees the finished reply.
    let stored = messages(&db, chat.id).await;
    assert_eq!(stored.len(), 2);
    let (user, assistant) = (&stored[0], &stored[1]);
    assert_eq!(user.id, started.user_message.id);
    assert_eq!(user.role, Role::User);
    assert_eq!(text_of(user), "hello launcher");
    assert_eq!(assistant.id, started.assistant_message.id);
    assert_eq!(assistant.status, MessageStatus::Complete);
    assert!(text_of(assistant).contains("hello launcher"));
}

/// A run stopped at its time limit stores what it wrote and why it ended, and the chat can go
/// on (#292).
#[tokio::test(flavor = "multi_thread")]
async fn a_run_stopped_at_its_time_limit_says_so_and_can_be_continued() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let sink = Collector::default();
    let limited = RunParams {
        time_limit: Some(Duration::from_millis(1)),
        // Long enough that the simulated model can't finish echoing it in time.
        ..params(chat.id, simulated(), &"word ".repeat(2_000))
    };
    launch(&h.services, limited, sink.clone(), |_| {})
        .await
        .unwrap();
    sink.wait().await;
    let stored = messages(&db, chat.id).await;
    let reply = stored.last().unwrap();
    assert_eq!(reply.status, MessageStatus::Complete);
    assert_eq!(reply.end_reason, Some(StopReason::TimeLimit));

    // The coordinator lets go of the chat just after the terminal event.
    tokio::time::timeout(Duration::from_secs(30), async {
        while h.services.coordinator.active_run(chat.id).is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the coordinator kept the stopped run");
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, simulated(), "Continue the task."),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    let stored = messages(&db, chat.id).await;
    assert_eq!(stored.len(), 4);
    assert_eq!(stored[3].end_reason, Some(StopReason::EndTurn));
}

#[tokio::test(flavor = "multi_thread")]
async fn rejected_turns_leave_history_untouched() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let chat_id = chat.id;
    let first = db
        .call(move |c| {
            let user = repo::append_message(
                c,
                chat_id,
                Role::User,
                &[ContentBlock::Text { text: "q".into() }],
                &[],
            )?;
            repo::append_message(
                c,
                chat_id,
                Role::Assistant,
                &[ContentBlock::Text { text: "a".into() }],
                &[],
            )?;
            Ok(user)
        })
        .await
        .unwrap();
    let before = messages(&db, chat_id).await;

    // A text-only model; never contacted, since the attachment gate runs first.
    let text_only = h
        .services
        .providers
        .save(ProviderInput {
            id: None,
            name: "Text only".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:9/v1".into(),
            default_model: Some("text-model".into()),
            api_key: Some("unused".into()),
            include_usage: true,
            context_window: None,
            model_context_windows: HashMap::new(),
            tls_mode: TlsMode::System,
            tls_ca_pem: None,
            image_support: ImageSupport::Never,
            hidden_models: Vec::new(),
        })
        .unwrap();
    let image_path = h.root.join("pixel.png");
    std::fs::write(&image_path, b"\x89PNG\r\n\x1a\n\0\0\0\0").unwrap();
    let store = h.services.attachments.clone();
    let prepared = store.prepare(store.load(&image_path).unwrap()).unwrap();
    let image = db.call(move |c| store.commit(c, prepared)).await.unwrap();

    // Every case asks to retry from the first turn, so a truncation would show.
    let retry = |model: Option<ModelRef>, prompt: &str, attachments: Vec<String>| RunParams {
        attachment_ids: attachments,
        replace_from: Some(first.clone()),
        ..params(chat_id, model, prompt)
    };
    let cases = [
        ("empty prompt", retry(simulated(), "   ", Vec::new())),
        (
            "over-limit prompt",
            retry(simulated(), &"x".repeat(MAX_PROMPT_CHARS + 1), Vec::new()),
        ),
        (
            "rejected attachment",
            retry(
                Some(ModelRef {
                    provider_id: text_only.id.clone(),
                    model: "text-model".into(),
                }),
                "look",
                vec![image.id.clone()],
            ),
        ),
    ];
    for (case, p) in cases {
        let sink = Collector::default();
        let err = launch(&h.services, p, sink.clone(), sink.on_prepared())
            .await
            .expect_err(case);
        assert!(matches!(err, Error::InvalidInput(_)), "{case}: {err:?}");
        if case == "rejected attachment" {
            assert!(err.to_string().contains("does not accept image"), "{err}");
        }
        assert!(sink.log.lock().unwrap().is_empty(), "{case}");
        assert_eq!(messages(&db, chat_id).await, before, "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_chat_ignores_caller_model() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db
        .call(|c| {
            let agent = agents_repo::save_agent(
                c,
                AgentInput {
                    id: None,
                    name: "Echo".into(),
                    description: String::new(),
                    default_model: ModelRef {
                        provider_id: SIMULATED_PROVIDER_ID.into(),
                        model: SIMULATED_MODEL.into(),
                    },
                    fallback_model: None,
                    system_prompt: String::new(),
                    servers: Vec::new(),
                    max_tool_steps: None,
                },
            )?;
            repo::create_chat_with(c, "t", Some(agent.id), None)
        })
        .await
        .unwrap();
    let sink = Collector::default();
    let caller_choice = Some(ModelRef {
        provider_id: "no-such-provider".into(),
        model: "no-such-model".into(),
    });

    let started = launch(
        &h.services,
        params(chat.id, caller_choice, "hi"),
        sink.clone(),
        sink.on_prepared(),
    )
    .await
    .unwrap();
    sink.wait().await;

    assert_eq!(
        started.assistant_message.model.as_deref(),
        Some(SIMULATED_MODEL)
    );
    assert_eq!(
        started.chat.provider_id.as_deref(),
        Some(SIMULATED_PROVIDER_ID)
    );
    let stored = messages(&db, chat.id).await;
    assert_eq!(stored[1].status, MessageStatus::Complete);
    assert!(text_of(&stored[1]).contains(SIMULATED_MODEL));
}

const WRITE_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"write_file","arguments":"{\"path\":\"notes/hi.txt\",\"content\":\"hello\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
const CHART_INLINE_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_c","type":"function","function":{"name":"show_chart","arguments":"{\"type\":\"bar\",\"title\":\"Sales\",\"series\":[{\"name\":\"EU\",\"points\":[{\"x\":\"Q1\",\"y\":3},{\"x\":\"Q2\",\"y\":5}]}]}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
const CHART_FILE_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_f","type":"function","function":{"name":"show_chart","arguments":"{\"type\":\"line\",\"title\":\"Daily\",\"data_file\":\"d.csv\",\"x_column\":\"day\",\"y_columns\":[\"visits\"]}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
const CANVAS_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_v","type":"function","function":{"name":"show_canvas","arguments":"{\"title\":\"Counter\",\"html\":\"<button id=b>0</button><script>b.onclick=()=>b.textContent++</script>\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
const EMPTY_CANVAS_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_e","type":"function","function":{"name":"show_canvas","arguments":"{\"title\":\"Blank\",\"html\":\" \"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
/// Works the same in bash and PowerShell.
const RUN_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_r","type":"function","function":{"name":"run_command","arguments":"{\"command\":\"echo ran; echo hi > made.txt\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
/// A model response that calls `calls` (name, arguments) in one step.
fn tool_calls_sse(calls: &[(&str, serde_json::Value)]) -> &'static str {
    let calls: Vec<serde_json::Value> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, arguments))| {
            serde_json::json!({
                "index": i, "id": format!("call_{i}"), "type": "function",
                "function": { "name": name, "arguments": arguments.to_string() },
            })
        })
        .collect();
    let delta = serde_json::json!({ "choices": [{
        "index": 0, "delta": { "tool_calls": calls }, "finish_reason": null,
    }] });
    let sse = format!(
        "data: {delta}\n\ndata: {}\n\ndata: [DONE]\n\n",
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#
    );
    Box::leak(sse.into_boxed_str())
}

/// Names a granted folder as `@Videos` inside the command, which the shell can't use.
const ALIAS_IN_COMMAND_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"run_command","arguments":"{\"command\":\"find @Videos -iname '*name*'\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
/// Writes in the workspace, then tries to read the app's settings in the data root. Works
/// the same in bash and PowerShell.
#[cfg(any(target_os = "macos", windows))]
const CONFINED_RUN_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_r","type":"function","function":{"name":"run_command","arguments":"{\"command\":\"echo hi > made.txt; cat ../../settings.json\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
/// Commits in a new repository in the workspace, setting no identity, and prints who the
/// commit's author and committer are. Works the same in bash and PowerShell.
const GIT_COMMIT_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_g","type":"function","function":{"name":"run_command","arguments":"{\"command\":\"git init -q r; cd r; git config --global alias.kept was-kept; git config --global --get alias.kept; git commit -q --allow-empty -m x; git log -1 --format=A:%an:%ae:C:%cn:%ce\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
/// Fetches from a domain nobody allowed (the user is asked) and one blocked in Settings.
#[cfg(target_os = "macos")]
const FETCH_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_f","type":"function","function":{"name":"run_command","arguments":"{\"command\":\"curl -s -o /dev/null -w '%{http_code} ' http://asked.example/ http://blocked.example/\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
/// Searches an attachment's workspace copy.
const SEARCH_INPUT_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_s","type":"function","function":{"name":"search_files","arguments":"{\"path\":\"inputs/notes.txt\",\"pattern\":\"hidden passage\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
/// Searches the workspace.
const SEARCH_CALL: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_s","type":"function","function":{"name":"search_files","arguments":"{\"pattern\":\"anything\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\ndata: [DONE]\n\n"
);
const DONE_TEXT: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"content":"done"},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
    "\n\ndata: [DONE]\n\n"
);

/// An OpenAI-compatible provider pointed at a scripted mock; returns its model ref and the
/// captured requests.
async fn scripted(
    h: &Harness,
    responses: Vec<&'static str>,
) -> (ModelRef, tokio::sync::oneshot::Receiver<Vec<String>>) {
    scripted_on(&h.services, responses).await
}

async fn scripted_on(
    services: &RunServices,
    responses: Vec<&'static str>,
) -> (ModelRef, tokio::sync::oneshot::Receiver<Vec<String>>) {
    let (origin, requests) = common::serve_many(responses).await;
    let p = services
        .providers
        .save(ProviderInput {
            id: None,
            name: "Mock".into(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: format!("{origin}/v1"),
            default_model: Some("mock".into()),
            api_key: None,
            include_usage: false,
            context_window: Some(32_000),
            model_context_windows: HashMap::new(),
            tls_mode: TlsMode::System,
            tls_ca_pem: None,
            image_support: ImageSupport::Never,
            hidden_models: Vec::new(),
        })
        .unwrap();
    (
        ModelRef {
            provider_id: p.id,
            model: "mock".into(),
        },
        requests,
    )
}

fn enable_native(h: &Harness) {
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": { "enabled": true } }))
        .unwrap();
}

fn offered_tools(raw: &str) -> Vec<String> {
    common::request_json(raw)["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn native_tools_work_without_any_mcp_server() {
    let h = harness();
    enable_native(&h);
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![WRITE_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "write a note"),
        sink.clone(),
        sink.on_prepared(),
    )
    .await
    .unwrap();
    sink.wait().await;

    let requests = requests.await.unwrap();
    let offered = offered_tools(&requests[0]);
    for t in [
        "read_file",
        "list_files",
        "preview_data",
        "search_files",
        "write_file",
        "edit_file",
    ] {
        assert!(
            offered.iter().any(|o| o == t),
            "{t} not offered: {offered:?}"
        );
    }
    let system = common::request_json(&requests[0])["messages"][0]["content"].to_string();
    assert!(system.contains("built-in native tools"), "{system}");
    let file = h
        .services
        .native
        .workspace_path(chat.id)
        .join("notes/hi.txt");
    assert_eq!(std::fs::read_to_string(file).unwrap(), "hello");
    assert!(h
        .services
        .native
        .workspace_path(chat.id)
        .join("inputs")
        .is_dir());

    let stored = messages(&db, chat.id).await;
    let result = stored
        .iter()
        .flat_map(|m| &m.blocks)
        .find_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .expect("tool result stored");
    assert!(!result.1, "{:?}", result.0);
    assert!(result.0.to_string().contains("notes/hi.txt"));
    assert_eq!(stored.last().unwrap().status, MessageStatus::Complete);
}

/// The whole file is in the workspace: a passage past the excerpt the model was sent is
/// found through its `inputs/` path, with commands disabled.
#[tokio::test(flavor = "multi_thread")]
async fn search_finds_text_past_an_attachments_excerpt() {
    let h = harness();
    h.services
        .settings
        .update(&serde_json::json!({
            "native_tools": { "enabled": true, "tool_policies": { "run_command": "block" } }
        }))
        .unwrap();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let body = format!(
        "{}the hidden passage is here\n",
        "filler line\n".repeat(6_000)
    );
    let id = attach_notes(&h, "big", &body).await;
    let (model, requests) = scripted(&h, vec![SEARCH_INPUT_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        RunParams {
            attachment_ids: vec![id],
            ..params(chat.id, Some(model), "find the hidden passage")
        },
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;

    let requests = requests.await.unwrap();
    let sent = user_text(&requests[0]);
    assert!(
        sent.contains("truncated") && !sent.contains("hidden passage is"),
        "past it"
    );
    let offered = offered_tools(&requests[0]);
    assert!(offered.iter().any(|t| t == "search_files"), "{offered:?}");
    assert!(!offered.iter().any(|t| t == "run_command"), "{offered:?}");
    let (content, is_error) = tool_result(&db, chat.id).await;
    let text = content.to_string();
    assert!(!is_error, "{text}");
    assert!(
        text.contains("inputs/notes.txt\\n6001: the hidden passage is here"),
        "{text}"
    );
}

/// An agent saved before `search_files` existed has no entry for it: it takes the stricter of
/// the agent's `read_file` and `list_files` permissions, so a scheduled run searches without
/// waiting for an approval, unless the agent's New tools is Off or it can't read or list files.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_saved_before_search_existed_searches_as_it_reads() {
    let h = harness();
    enable_native(&h);
    let db = h.services.db.clone();
    let agent_chat = |default_model: ModelRef,
                      new_tools: ToolPolicy,
                      read_file: ToolPolicy,
                      list_files: ToolPolicy| {
        let db = db.clone();
        async move {
            db.call(move |c| {
                let agent = agents_repo::save_agent(
                    c,
                    AgentInput {
                        id: None,
                        name: "Reader".into(),
                        description: String::new(),
                        default_model,
                        fallback_model: None,
                        system_prompt: String::new(),
                        servers: vec![AgentServerAccess {
                            server_id: NATIVE_SERVER_ID.into(),
                            tools: None,
                            default_policy: Some(new_tools),
                            policies: [
                                ("read_file".to_owned(), read_file),
                                ("list_files".to_owned(), list_files),
                                ("preview_data".to_owned(), ToolPolicy::AlwaysAllow),
                                ("write_file".to_owned(), ToolPolicy::Ask),
                                ("edit_file".to_owned(), ToolPolicy::Ask),
                                ("run_command".to_owned(), ToolPolicy::Ask),
                            ]
                            .into(),
                        }],
                        max_tool_steps: None,
                    },
                )?;
                repo::create_chat_with(c, "t", Some(agent.id), None)
            })
            .await
            .unwrap()
            .id
        }
    };
    let unattended = |chat, model| RunParams {
        unattended: true,
        ..params(chat, Some(model), "search")
    };

    let (model, _) = scripted(&h, vec![SEARCH_CALL, DONE_TEXT]).await;
    let allow = ToolPolicy::AlwaysAllow;
    let chat = agent_chat(model.clone(), ToolPolicy::Ask, allow, allow).await;
    let sink = Collector::default();
    launch(&h.services, unattended(chat, model), sink.clone(), |_| {})
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), sink.wait())
        .await
        .expect("ran without waiting for an approval");
    let (content, is_error) = tool_result(&db, chat).await;
    assert!(!is_error, "{content}");

    for (new_tools, read_file, list_files) in [
        (ToolPolicy::Block, allow, allow),
        (ToolPolicy::Ask, ToolPolicy::Block, allow),
        (ToolPolicy::Ask, allow, ToolPolicy::Block),
    ] {
        let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
        let chat = agent_chat(model.clone(), new_tools, read_file, list_files).await;
        let sink = Collector::default();
        launch(&h.services, unattended(chat, model), sink.clone(), |_| {})
            .await
            .unwrap();
        sink.wait().await;
        let offered = offered_tools(&requests.await.unwrap()[0]);
        assert!(
            !offered.iter().any(|t| t == "search_files")
                && offered.iter().any(|t| t == "preview_data"),
            "New tools {new_tools:?}, read {read_file:?}, list {list_files:?}: {offered:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn native_tools_are_offered_only_where_allowed() {
    let h = harness();
    let db = h.services.db.clone();
    let run = |model: ModelRef, chat: ChatId| {
        let sink = Collector::default();
        let services = h.services.clone();
        async move {
            launch(
                &services,
                params(chat, Some(model), "hi"),
                sink.clone(),
                |_| {},
            )
            .await
            .unwrap();
            sink.wait().await;
        }
    };

    // Off in Settings (the default): only the artifact tools, which are on by default.
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    run(model, chat.id).await;
    assert_eq!(
        offered_tools(&requests.await.unwrap()[0]),
        ["show_chart", "show_canvas"]
    );

    // On in Settings, but turned off in this chat.
    enable_native(&h);
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let id = chat.id;
    db.call(move |c| {
        let mut o = ChatToolOverrides::default();
        o.set_server_off(NATIVE_SERVER_ID, true);
        repo::set_tool_overrides(c, id, &o)
    })
    .await
    .unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    run(model, chat.id).await;
    assert_eq!(
        offered_tools(&requests.await.unwrap()[0]),
        ["show_chart", "show_canvas"]
    );

    // An agent without a `builtin:native` entry.
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    let default_model = model.clone();
    let chat = db
        .call(move |c| {
            let agent = agents_repo::save_agent(
                c,
                AgentInput {
                    id: None,
                    name: "Plain".into(),
                    description: String::new(),
                    default_model,
                    fallback_model: None,
                    system_prompt: String::new(),
                    servers: Vec::new(),
                    max_tool_steps: None,
                },
            )?;
            repo::create_chat_with(c, "t", Some(agent.id), None)
        })
        .await
        .unwrap();
    run(model, chat.id).await;
    assert!(offered_tools(&requests.await.unwrap()[0]).is_empty());
    assert!(!h.services.native.workspace_path(chat.id).exists());
}

/// Every user message's text in a captured request, joined.
fn user_text(raw: &str) -> String {
    let request = common::request_json(raw);
    let mut out = String::new();
    for m in request["messages"].as_array().unwrap() {
        if m["role"] != "user" {
            continue;
        }
        match &m["content"] {
            serde_json::Value::String(s) => out.push_str(s),
            serde_json::Value::Array(parts) => {
                for p in parts {
                    out.push_str(p["text"].as_str().unwrap_or_default());
                }
            }
            _ => {}
        }
        out.push('\n');
    }
    out
}

/// Imports a text file called `notes.txt` (from its own folder `dir`); returns its id.
async fn attach_notes(h: &Harness, dir: &str, body: &str) -> String {
    let src = h.root.join(dir).join("notes.txt");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, body).unwrap();
    let store = h.services.attachments.clone();
    h.services
        .db
        .call(move |c| store.import_file(c, &src))
        .await
        .unwrap()
        .id
}

/// Runs one turn with these attachments against a model that just answers; returns the
/// raw first request.
async fn answered_turn(h: &Harness, chat: ChatId, ids: Vec<String>) -> String {
    let (model, requests) = scripted(h, vec![DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        RunParams {
            attachment_ids: ids,
            ..params(chat, Some(model), "use it")
        },
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    requests.await.unwrap().remove(0)
}

/// Rows in `workspace_inputs` for a chat.
async fn recorded_inputs(db: &Db, chat: ChatId) -> i64 {
    db.call(move |c| {
        Ok(c.query_row(
            "SELECT COUNT(*) FROM workspace_inputs WHERE chat_id = ?1",
            [chat.to_string()],
            |r| r.get(0),
        )
        .unwrap())
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn attachments_are_in_the_workspace_with_their_path_before_the_first_request() {
    let h = harness();
    enable_native(&h);
    let db = h.services.db.clone();

    // Without attachments, nothing is made until a tool needs the workspace.
    let plain = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    answered_turn(&h, plain.id, Vec::new()).await;
    assert!(!h.services.native.workspace_path(plain.id).exists());

    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let inputs = h.services.native.workspace_path(chat.id).join("inputs");
    let read = |name: &str| std::fs::read_to_string(inputs.join(name)).unwrap();

    // No tool call is made: the copy is there because the run started.
    let first = attach_notes(&h, "a", "one").await;
    let raw = answered_turn(&h, chat.id, vec![first]).await;
    assert_eq!(read("notes.txt"), "one");
    let text = user_text(&raw);
    assert!(
        text.contains(r#"chars="3" path="inputs/notes.txt">"#),
        "{text}"
    );
    let system = common::request_json(&raw)["messages"][0]["content"].to_string();
    assert!(
        system.contains("never recreate it from the inline attachment with write_file"),
        "{system}"
    );

    // The model edited its copy; a different file with the same name arrives. The first
    // keeps its path (and the edit), the new one gets a suffixed name.
    std::fs::write(inputs.join("notes.txt"), "edited").unwrap();
    let second = attach_notes(&h, "b", "two").await;
    let text = user_text(&answered_turn(&h, chat.id, vec![second]).await);
    assert!(text.contains("path=\"inputs/notes.txt\">\none"), "{text}");
    assert!(
        text.contains("path=\"inputs/notes (2).txt\">\ntwo"),
        "{text}"
    );
    assert_eq!(read("notes.txt"), "edited");
    assert_eq!(read("notes (2).txt"), "two");

    // A deleted copy is put back under the same name, with the original bytes.
    std::fs::remove_file(inputs.join("notes (2).txt")).unwrap();
    let text = user_text(&answered_turn(&h, chat.id, Vec::new()).await);
    assert!(
        text.contains("path=\"inputs/notes (2).txt\">\ntwo"),
        "{text}"
    );
    assert_eq!(read("notes (2).txt"), "two");

    // With the native tools off, no tag has a path.
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": { "enabled": false } }))
        .unwrap();
    let text = user_text(&answered_turn(&h, chat.id, Vec::new()).await);
    assert!(text.contains("<attachment name=\"notes.txt\""), "{text}");
    assert!(!text.contains("path="), "{text}");

    // The recorded names go with the chat.
    assert_eq!(recorded_inputs(&db, chat.id).await, 2);
    db.call(move |c| repo::delete_chat(c, chat.id))
        .await
        .unwrap();
    assert_eq!(recorded_inputs(&db, chat.id).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_is_shown_only_once_its_name_is_recorded() {
    let h = harness();
    enable_native(&h);
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let inputs = h.services.native.workspace_path(chat.id).join("inputs");
    let refuse = |on: bool| {
        db.call(move |c| {
            c.execute_batch(if on {
                "CREATE TRIGGER refuse BEFORE INSERT ON workspace_inputs
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;"
            } else {
                "DROP TRIGGER refuse;"
            })
            .unwrap();
            Ok(())
        })
    };

    // Copied, but the name can't be recorded: the model isn't shown the path.
    refuse(true).await.unwrap();
    let id = attach_notes(&h, "a", "one").await;
    let text = user_text(&answered_turn(&h, chat.id, vec![id]).await);
    assert!(text.contains("<attachment name=\"notes.txt\""), "{text}");
    assert!(!text.contains("path="), "{text}");
    assert!(inputs.join("notes.txt").is_file());
    assert_eq!(recorded_inputs(&db, chat.id).await, 0);

    // The next run finds the same copy, records it and shows it.
    refuse(false).await.unwrap();
    let text = user_text(&answered_turn(&h, chat.id, Vec::new()).await);
    assert!(text.contains("path=\"inputs/notes.txt\">\none"), "{text}");
    assert!(!inputs.join("notes (2).txt").exists());
    assert_eq!(recorded_inputs(&db, chat.id).await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn run_command_needs_the_unsandboxed_opt_in_and_runs_in_the_workspace() {
    let h = harness_with(Sandbox::with_backend(Arc::new(NullBackend)));
    enable_native(&h);
    let db = h.services.db.clone();
    // No sandbox backend and no opt-in: hidden, and not reported as disabled either.
    assert!(!h.services.native.sandbox().enforced());
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "hi"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    let first = &requests.await.unwrap()[0];
    assert!(!offered_tools(first).iter().any(|t| t == "run_command"));
    assert!(!first.contains("run_command"), "not mentioned anywhere");

    // Opted in (and allowed without asking, so the scripted run doesn't wait).
    h.services.settings.set_unsandboxed_commands(true).unwrap();
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "tool_policies": { "run_command": "always_allow" }
        } }))
        .unwrap();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![RUN_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "run"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    let requests = requests.await.unwrap();
    assert!(offered_tools(&requests[0])
        .iter()
        .any(|t| t == "run_command"));
    let system = common::request_json(&requests[0])["messages"][0]["content"].to_string();
    assert!(
        system.contains("`run_command` runs shell commands"),
        "{system}"
    );
    let state = user_text(&requests[0]);
    assert!(state.contains("Commands: not sandboxed."), "{state}");
    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(!is_error, "{content}");
    let text = content.to_string();
    assert!(
        text.contains("Exit code: 0") && text.contains("ran"),
        "{text}"
    );
    let ws = h.services.native.workspace_path(chat.id);
    assert!(ws.join("made.txt").is_file(), "ran in the workspace");
    assert!(ws.join(".home").is_dir() && ws.join(".tmp").is_dir());
}

/// Enforces nothing but says it does; counts its network checks and records which commands
/// came with a proxy.
struct FakeSandbox {
    network: bool,
    checks: AtomicUsize,
    proxied: Mutex<Vec<bool>>,
    /// Makes the check wait: it sends on the first, then waits for the second.
    hold: Option<(
        std::sync::mpsc::Sender<()>,
        Mutex<std::sync::mpsc::Receiver<()>>,
    )>,
}

impl SandboxBackend for FakeSandbox {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn probe(&self) -> Probe {
        Probe::Enforced
    }
    fn confine(&self, launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String> {
        let proxied = matches!(policy.network, Network::Proxy { .. });
        self.proxied.lock().unwrap().push(proxied);
        Ok(Confined::Launch(launch))
    }
    fn probe_network(&self) -> bool {
        self.checks.fetch_add(1, Ordering::SeqCst);
        if let Some((started, go_on)) = &self.hold {
            started.send(()).unwrap();
            go_on.lock().unwrap().recv().unwrap();
        }
        self.network
    }
}

/// Stop while the first networked command waits for the check: the run ends at once, the
/// command never starts, and the check's result is kept for the next one.
#[tokio::test(flavor = "multi_thread")]
async fn stopping_during_the_network_check_never_starts_the_command() {
    let (started, has_started) = std::sync::mpsc::channel();
    let (go_on, wait) = std::sync::mpsc::channel();
    let backend = Arc::new(FakeSandbox {
        network: true,
        checks: AtomicUsize::new(0),
        proxied: Mutex::default(),
        hold: Some((started, Mutex::new(wait))),
    });
    let h = harness_with(Sandbox::with_backend(backend.clone()));
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "enabled": true,
            "tool_policies": { "run_command": "always_allow" }
        } }))
        .unwrap();
    h.services.settings.set_name_lookups(true).unwrap();
    let db = h.services.db.clone();

    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, _requests) = scripted(&h, vec![RUN_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    let run = launch(
        &h.services,
        params(chat.id, Some(model), "go"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    tokio::task::spawn_blocking(move || has_started.recv_timeout(Duration::from_secs(30)))
        .await
        .unwrap()
        .expect("the command has the network checked");
    assert!(h.services.coordinator.cancel(run.run_id));
    // Before the check is let go on: stopping doesn't wait for it.
    let stopped = tokio::time::timeout(Duration::from_secs(30), sink.wait()).await;
    go_on.send(()).unwrap();
    assert!(stopped.is_ok(), "stopping waited for the check");

    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, _requests) = scripted(&h, vec![RUN_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "go"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    assert_eq!(backend.checks.load(Ordering::SeqCst), 1);
    assert_eq!(
        *backend.proxied.lock().unwrap(),
        [true],
        "only the second command started"
    );
}

/// The sandbox's network check waits for the first command that may use the network (#169):
/// runs without one, and commands without network, never start it. Until it has passed no
/// command gets a proxy, and where it fails the model is told: in that command's result, and
/// with the next message, while the system prompt stays the same (#156).
#[tokio::test(flavor = "multi_thread")]
async fn the_first_networked_command_runs_the_network_check() {
    /// Runs one turn; returns the system prompt and the run state its messages carry.
    async fn turn(h: &Harness, chat_id: ChatId, responses: Vec<&'static str>) -> (String, String) {
        let (model, requests) = scripted(h, responses).await;
        let sink = Collector::default();
        launch(
            &h.services,
            params(chat_id, Some(model), "go"),
            sink.clone(),
            |_| {},
        )
        .await
        .unwrap();
        sink.wait().await;
        let requests = requests.await.unwrap();
        assert!(offered_tools(&requests[0])
            .iter()
            .any(|t| t == "run_command"));
        let system = common::request_json(&requests[0])["messages"][0]["content"].to_string();
        // Without the messages' own text, which can hold the time.
        let state = user_text(&requests[0])
            .split("<context_update>")
            .filter_map(|s| s.split_once("</context_update>"))
            .map(|(block, _)| block.to_owned())
            .collect();
        (system, state)
    }

    for works in [true, false] {
        let backend = Arc::new(FakeSandbox {
            network: works,
            checks: AtomicUsize::new(0),
            proxied: Mutex::default(),
            hold: None,
        });
        let h = harness_with(Sandbox::with_backend(backend.clone()));
        let checks = || backend.checks.load(Ordering::SeqCst);
        let set_network = |mode: &str| {
            h.services
                .settings
                .update(&serde_json::json!({ "native_tools": {
                    "enabled": true,
                    "network": mode,
                    "tool_policies": { "run_command": "always_allow" }
                } }))
                .unwrap();
        };
        let db = h.services.db.clone();
        let new_chat = || db.call(|c| repo::create_chat(c, "t"));

        // Commands may use the network, but none runs.
        set_network("ask");
        let chat = new_chat().await.unwrap();
        let before = turn(&h, chat.id, vec![DONE_TEXT]).await;
        assert!(before.1.contains("through the proxy only"), "{before:?}");
        assert_eq!(checks(), 0, "a run without a command");

        // A command runs, without network.
        set_network("off");
        let chat = new_chat().await.unwrap();
        let (_, state) = turn(&h, chat.id, vec![RUN_CALL, DONE_TEXT]).await;
        assert!(state.contains("no network access"), "{state}");
        assert_eq!(checks(), 0, "a command without network");

        // The first that may use it, then another.
        set_network("ask");
        let chat = new_chat().await.unwrap();
        let checked = turn(&h, chat.id, vec![RUN_CALL, DONE_TEXT]).await;
        assert_eq!(checked, before, "described before the check has run");
        assert_eq!(checks(), 1);
        let (content, is_error) = tool_result(&db, chat.id).await;
        let text = content.to_string();
        assert!(!is_error && text.contains("Exit code: 0"), "{text}");
        assert_eq!(
            text.contains("[Network: none for commands"),
            !works,
            "{text}"
        );
        // The chat goes on: a failed check is news, a passed one isn't.
        let (system, state) = turn(&h, chat.id, vec![DONE_TEXT]).await;
        assert_eq!(system, checked.0);
        let update = state
            .strip_prefix(&checked.1)
            .expect("what was said before is repeated");
        assert_eq!(update.contains("no network access"), !works, "{update}");
        assert_eq!(update.is_empty(), works, "{update}");
        let chat = new_chat().await.unwrap();
        let after = turn(&h, chat.id, vec![RUN_CALL, DONE_TEXT]).await;
        assert_eq!(checks(), 1, "the result is kept");
        if works {
            assert_eq!(after, before);
        } else {
            assert!(after.1.contains("no network access"), "{after:?}");
        }
        assert_eq!(*backend.proxied.lock().unwrap(), [false, works, works]);
    }
}

/// macOS: Seatbelt confines commands, so `run_command` is offered without the opt-in and
/// can't reach the app's data around the workspace.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn run_command_is_sandboxed_without_the_opt_in_on_macos() {
    let h = harness();
    let state = a_sandboxed_command_is_confined(&h, "Operation not permitted").await;
    // The run state gives the proxy's rules before the check too, so it doesn't show this.
    assert_eq!(
        h.services.native.sandbox().network_checked(),
        Some(true),
        "the sandbox's network check failed on this computer"
    );
    assert_asks_for_every_domain(&state);
}

/// Windows: the same with a BaseContainer. Its commands could also look up any domain name,
/// so they get no network until the user allows that. Needs Windows 11 24H2 or later, so
/// run by hand: `cargo test -p agent-core --test launcher -- --ignored sandboxed`.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Windows 11 24H2 or later"]
async fn run_command_is_sandboxed_without_the_opt_in_on_windows() {
    let h = harness();
    let state = a_sandboxed_command_is_confined(&h, "Access is denied").await;
    // "No network" below is the default, not a failed check: nothing has run one (#169).
    assert_eq!(h.services.native.sandbox().network_checked(), None);
    assert!(
        state.contains("Commands: sandboxed, with no network access"),
        "{state}"
    );

    // With name lookups allowed, commands get the proxy and are as confined as before. The
    // first one runs the network check.
    h.services.settings.set_name_lookups(true).unwrap();
    let state = a_sandboxed_command_is_confined(&h, "Access is denied").await;
    assert_eq!(
        h.services.native.sandbox().network_checked(),
        Some(true),
        "the sandbox's network check failed on this computer"
    );
    assert_asks_for_every_domain(&state);
}

/// The run state gives commands the proxy. Ask is the default network mode; nothing is
/// allowed until the user says so.
#[cfg(any(target_os = "macos", windows))]
fn assert_asks_for_every_domain(state: &str) {
    for expected in [
        "network access through the proxy only",
        "Allowed domains: none yet.",
        "the user is asked while the command waits",
    ] {
        assert!(state.contains(expected), "no {expected:?} in: {state}");
    }
    assert!(!state.contains("no network access"), "{state}");
}

/// Runs a command in a new chat without the unsandboxed opt-in, checks that it can write in
/// the workspace but not read the app's data (`denial` is the system's error), and returns
/// the first message, with the run state.
#[cfg(any(target_os = "macos", windows))]
async fn a_sandboxed_command_is_confined(h: &Harness, denial: &str) -> String {
    enable_native(h);
    assert!(h.services.native.sandbox().enforced());
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "tool_policies": { "run_command": "always_allow" }
        } }))
        .unwrap();
    assert!(
        !h.services
            .settings
            .get()
            .native_tools
            .allow_unsandboxed_commands
    );
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(h, vec![CONFINED_RUN_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "run"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    let requests = requests.await.unwrap();
    assert!(offered_tools(&requests[0])
        .iter()
        .any(|t| t == "run_command"));
    let state = user_text(&requests[0]);
    assert!(state.contains("Commands: sandboxed,"), "{state}");
    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(!is_error, "{content}");
    let text = content.to_string();
    assert!(
        text.contains("Exit code: 1") && text.contains(denial),
        "{text}"
    );
    assert!(text.contains("the sandbox blocked it"), "explained: {text}");
    assert!(h
        .services
        .native
        .workspace_path(chat.id)
        .join("made.txt")
        .is_file());
    state
}

/// Commits made by a command need no identity: the app commits them, and authors them
/// unless the user chose an author in Settings. Unsandboxed here, so it runs everywhere
/// (and its `git config --global` isn't refused: nothing stops an unsandboxed command).
#[tokio::test(flavor = "multi_thread")]
async fn a_commands_commits_have_an_identity_without_setup() {
    if !has_git() {
        eprintln!("skipped: no git");
        return;
    }
    let h = harness_with(Sandbox::with_backend(Arc::new(NullBackend)));
    h.services.settings.set_unsandboxed_commands(true).unwrap();
    let app = git::app_identity();
    let committer = format!("C:{}:{}", app.name, app.email);
    let out = commit_in_a_command(&h, None).await;
    assert!(
        out.contains(&format!("A:{}:{}:{committer}", app.name, app.email)),
        "{out}"
    );
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "git_author": { "name": "Ada Lovelace", "email": "ada@example.com" }
        } }))
        .unwrap();
    let out = commit_in_a_command(&h, None).await;
    assert!(
        out.contains(&format!("A:Ada Lovelace:ada@example.com:{committer}")),
        "{out}"
    );
    // Another process (the app, while this one is the command line) turns it off, and
    // hasn't refreshed the file yet. This process's settings still hold the author (the
    // updates `commit_in_a_command` makes change nothing, so they don't save that copy);
    // its next command must not use it.
    let app_settings = SettingsStore::load(&resolve_data_root(Some(&h.root)).unwrap()).unwrap();
    app_settings
        .update(&serde_json::json!({ "native_tools": { "git_author": null } }))
        .unwrap();
    assert!(h.services.settings.get().native_tools.git_author.is_some());
    let out = commit_in_a_command(&h, None).await;
    assert!(
        out.contains(&format!("A:{}:{}:{committer}", app.name, app.email)),
        "{out}"
    );
}

/// macOS: the same in the sandbox.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn a_sandboxed_commands_commits_have_an_identity_on_macos() {
    a_sandboxed_commands_commits_have_an_identity(None).await;
}

/// Windows: the same in a BaseContainer. Needs Windows 11 24H2 or later, so run by hand:
/// `cargo test -p agent-core --test launcher -- --ignored sandboxed`.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Windows 11 24H2 or later, and git"]
async fn a_sandboxed_commands_commits_have_an_identity_on_windows() {
    // Granted to the chat: the sandbox reads only the system drive's program folders.
    let out = std::process::Command::new("where.exe")
        .arg("git")
        .output()
        .expect("where.exe");
    let found = String::from_utf8_lossy(&out.stdout);
    let git = std::path::Path::new(found.lines().next().expect("git on PATH").trim())
        .ancestors()
        .find(|a| a.join(r"cmd\git.exe").is_file())
        .expect("git's install folder")
        .to_path_buf();
    a_sandboxed_commands_commits_have_an_identity(Some(git)).await;
}

/// A command that names a granted folder as `@name` is refused with the fix (set
/// `workdir`) before the user is asked to approve it, and the prompt says how commands reach
/// granted folders (#247).
#[tokio::test(flavor = "multi_thread")]
async fn a_granted_folder_named_inside_a_command_is_refused_before_approval() {
    let h = harness_with(Sandbox::with_backend(Arc::new(NullBackend)));
    enable_native(&h);
    h.services.settings.set_unsandboxed_commands(true).unwrap();
    // `run_command` asks first: a refusal that came after approval would leave the run
    // waiting, and the timeout below would fail the test.
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "tool_policies": { "run_command": "ask" }
        } }))
        .unwrap();
    let outside = std::env::temp_dir().join(format!("opengent-grant-{}", uuid::Uuid::new_v4()));
    let videos = outside.join("Videos");
    std::fs::create_dir_all(&videos).unwrap();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let config = NativeToolsConfig {
        folders: vec![h.services.native.validate_grant(&videos, &[]).unwrap()],
        ..NativeToolsConfig::default()
    };
    assert_eq!(config.folders[0].name, "Videos");
    let scope = PermissionScope::Chat(chat.id);
    db.call(move |c| store_config(c, scope, config))
        .await
        .unwrap();
    let (model, requests) = scripted(&h, vec![ALIAS_IN_COMMAND_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    tokio::time::timeout(Duration::from_secs(30), async {
        launch(
            &h.services,
            params(chat.id, Some(model), "find my video"),
            sink.clone(),
            |_| {},
        )
        .await
        .unwrap();
        sink.wait().await;
    })
    .await
    .expect("the run never waited for approval");
    let requests = requests.await.unwrap();
    let system = common::request_json(&requests[0])["messages"][0]["content"].to_string();
    assert!(
        system.contains("set `workdir` to `@name`") && !system.contains("Videos"),
        "{system}"
    );
    let state = user_text(&requests[0]);
    assert!(state.contains("- @Videos (read-only)"), "{state}");
    let (content, is_error) = tool_result(&db, chat.id).await;
    let text = content.to_string();
    assert!(is_error, "{text}");
    assert!(
        text.contains("Not run: `@Videos`") && text.contains("set `workdir` to `@Videos`"),
        "{text}"
    );
    let asked = sink.log.lock().unwrap().iter().any(|e| {
        matches!(
            e,
            Entry::Event(RunEventPayload::ToolStatus {
                status: ToolCallStatus::PendingApproval,
                ..
            })
        )
    });
    assert!(!asked, "the refused command was put to the user");
    let _ = std::fs::remove_dir_all(&outside);
}

/// A refused call sent again unchanged in a later step runs as written (`@Videos` may mean
/// something else there), though not when repeated in the same response; command results
/// show host paths only as `@Videos`, `$WORKSPACE` and `[app data]`, and nothing the model
/// is sent names them; a command in a read-only folder writes through `WORKSPACE`; and file
/// content that names a folder isn't checked (#247).
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_command_runs_when_sent_again_and_no_host_path_reaches_the_model() {
    let h = harness_with(Sandbox::with_backend(Arc::new(NullBackend)));
    enable_native(&h);
    h.services.settings.set_unsandboxed_commands(true).unwrap();
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": { "tool_policies": {
            "run_command": "always_allow", "write_file": "always_allow"
        } } }))
        .unwrap();
    let outside = std::env::temp_dir().join(format!("opengent-grant-{}", uuid::Uuid::new_v4()));
    let videos = outside.join("Videos");
    std::fs::create_dir_all(&videos).unwrap();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let config = NativeToolsConfig {
        folders: vec![h.services.native.validate_grant(&videos, &[]).unwrap()],
        ..NativeToolsConfig::default()
    };
    let scope = PermissionScope::Chat(chat.id);
    db.call(move |c| store_config(c, scope, config))
        .await
        .unwrap();
    let find = || {
        (
            "run_command",
            serde_json::json!({ "command": "find @Videos -name x" }),
        )
    };
    let write_out = if cfg!(windows) {
        "Set-Content -Path \"$env:WORKSPACE/out.txt\" -Value hi"
    } else {
        "echo hi > \"$WORKSPACE/out.txt\""
    };
    let in_videos = |command: &str| {
        (
            "run_command",
            serde_json::json!({ "command": command, "workdir": "@Videos" }),
        )
    };
    let (model, requests) = scripted(
        &h,
        vec![
            tool_calls_sse(&[find(), find()]),
            tool_calls_sse(&[find()]),
            tool_calls_sse(&[in_videos("pwd")]),
            tool_calls_sse(&[in_videos(write_out)]),
            tool_calls_sse(&[in_videos("git config --global --show-origin --list")]),
            tool_calls_sse(&[(
                "write_file",
                serde_json::json!({ "path": "notes.txt", "content": "see @Videos" }),
            )]),
            DONE_TEXT,
        ],
    )
    .await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "find my video"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    let results = tool_results(&db, chat.id).await;
    assert_eq!(results.len(), 7, "{results:?}");
    let text = |i: usize| results[i].0.to_string();
    // Both copies in the first response are refused; the next step's runs.
    for i in [0, 1] {
        assert!(
            results[i].1 && text(i).contains("Not run: `@Videos`"),
            "{}",
            text(i)
        );
    }
    assert!(
        !text(2).contains("Not run") && text(2).contains("Exit code:"),
        "{}",
        text(2)
    );
    assert!(!results[3].1 && text(3).contains("@Videos"), "{}", text(3));
    assert!(!results[4].1, "{}", text(4));
    let ws = h.services.native.workspace_path(chat.id);
    assert!(ws.join("out.txt").is_file(), "{}", text(4));
    if has_git() {
        assert!(text(5).contains("[app data]"), "{}", text(5));
    }
    assert!(!results[6].1, "{}", text(6));
    assert_eq!(
        std::fs::read_to_string(ws.join("notes.txt")).unwrap(),
        "see @Videos"
    );
    // Nothing the model was sent names where the folder, the workspace or the app's data
    // are: the grant's parent and the data root both have unique names.
    let grant_parent = outside.file_name().unwrap().to_str().unwrap().to_owned();
    let data_root = h.root.file_name().unwrap().to_str().unwrap().to_owned();
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 7);
    for request in &requests {
        for name in [&grant_parent, &data_root] {
            assert!(
                !request.contains(name.as_str()),
                "{name} reached the model: {request}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&outside);
}

/// `read`: a folder to grant the chat read-only (where git is installed).
#[cfg(any(target_os = "macos", windows))]
async fn a_sandboxed_commands_commits_have_an_identity(read: Option<PathBuf>) {
    let h = harness();
    assert!(h.services.native.sandbox().enforced());
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "git_author": { "name": "Ada Lovelace", "email": "ada@example.com" }
        } }))
        .unwrap();
    let app = git::app_identity();
    let out = commit_in_a_command(&h, read).await;
    assert!(
        out.contains(&format!(
            "A:Ada Lovelace:ada@example.com:C:{}:{}",
            app.name, app.email
        )),
        "{out}"
    );
    // The command reads the app's git settings but can't change them.
    assert!(!out.contains("was-kept"), "{out}");
}

fn has_git() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Runs `GIT_COMMIT_CALL` in a new chat (run_command allowed without asking, `read`
/// granted read-only) and returns the command's result.
async fn commit_in_a_command(h: &Harness, read: Option<PathBuf>) -> String {
    enable_native(h);
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "tool_policies": { "run_command": "always_allow" }
        } }))
        .unwrap();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    if let Some(dir) = read {
        let config = NativeToolsConfig {
            folders: vec![h.services.native.validate_grant(&dir, &[]).unwrap()],
            ..NativeToolsConfig::default()
        };
        let scope = PermissionScope::Chat(chat.id);
        db.call(move |c| store_config(c, scope, config))
            .await
            .unwrap();
    }
    let (model, _requests) = scripted(h, vec![GIT_COMMIT_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "commit"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    let (content, is_error) = tool_result(&db, chat.id).await;
    let text = content.to_string();
    assert!(!is_error && text.contains("Exit code: 0"), "{text}");
    text
}

/// macOS: a command's request to a domain no list covers is put to the user while the
/// command waits; the answer reaches the command through its proxy. A run nobody watches
/// never asks.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_asks_to_reach_a_domain_and_gets_the_answer() {
    let h = harness();
    enable_native(&h);
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "tool_policies": { "run_command": "always_allow" },
            "blocked_domains": ["blocked.example"]
        } }))
        .unwrap();
    assert!(h.services.native.sandbox().network_available());
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![FETCH_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    let started = launch(
        &h.services,
        params(chat.id, Some(model), "fetch"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    let asked = |log: &[Entry]| {
        log.iter().find_map(|e| match e {
            Entry::Event(RunEventPayload::NetworkAsk {
                call_id,
                id,
                host,
                port,
            }) => Some((call_id.clone(), id.clone(), host.clone(), *port)),
            _ => None,
        })
    };
    let (call_id, id, host, port) = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(a) = asked(&sink.log.lock().unwrap()) {
                break a;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the command asked");
    assert_eq!(
        (call_id.as_str(), host.as_str(), port),
        ("call_f", "asked.example", 80)
    );
    assert!(h
        .services
        .coordinator
        .resolve_ask(started.run_id, &id, ApprovalDecision::Deny));
    assert!(
        !h.services
            .coordinator
            .resolve_ask(started.run_id, &id, ApprovalDecision::AllowOnce),
        "answered once"
    );
    sink.wait().await;
    requests.await.unwrap();
    assert!(sink.log.lock().unwrap().iter().any(|e| matches!(
        e,
        Entry::Event(RunEventPayload::AskClosed {
            decision: Some(ApprovalDecision::Deny),
            ..
        })
    )));
    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(!is_error, "{content}");
    let text = content.to_string();
    // Both refused with a 403; the second one's body (curl's `-o` covers only the first)
    // is the proxy's reason.
    assert_eq!(text.matches("403").count(), 2, "{text}");
    assert!(
        text.contains("network rules blocked blocked.example:80"),
        "{text}"
    );
    assert!(
        text.contains("asked.example:80 (the user denied it)")
            && text.contains("blocked.example:80 (it is on the blocked domains in Settings)"),
        "{text}"
    );

    // Unattended: the same command asks nothing and is refused.
    let chat = db.call(|c| repo::create_chat(c, "u")).await.unwrap();
    let (model, requests) = scripted(&h, vec![FETCH_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    let mut unattended = params(chat.id, Some(model), "fetch");
    unattended.unattended = true;
    launch(&h.services, unattended, sink.clone(), |_| {})
        .await
        .unwrap();
    sink.wait().await;
    requests.await.unwrap();
    assert!(asked(&sink.log.lock().unwrap()).is_none());
    let text = tool_result(&db, chat.id).await.0.to_string();
    assert!(
        text.contains("asked.example:80 (it isn't on the allowed domains)"),
        "{text}"
    );

    // Watched, but nobody can answer (a piped command line): the same, and the model isn't
    // told it will be asked.
    let chat = db.call(|c| repo::create_chat(c, "p")).await.unwrap();
    let (model, requests) = scripted(&h, vec![FETCH_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    let mut piped = params(chat.id, Some(model), "fetch");
    piped.can_ask = false;
    launch(&h.services, piped, sink.clone(), |_| {})
        .await
        .unwrap();
    sink.wait().await;
    let raw = requests.await.unwrap();
    assert!(asked(&sink.log.lock().unwrap()).is_none());
    let state = user_text(&raw[0]);
    assert!(
        state.contains("Other domains: refused.") && !state.contains("asked while"),
        "{state}"
    );
    let text = tool_result(&db, chat.id).await.0.to_string();
    assert!(
        text.contains("asked.example:80 (it isn't on the allowed domains)"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tool_disabled_in_settings_stays_off_in_every_chat_and_agent() {
    let h = harness();
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "enabled": true,
            "tool_policies": { "write_file": "block" }
        } }))
        .unwrap();
    let db = h.services.db.clone();
    let run = |model: ModelRef, chat: ChatId| {
        let sink = Collector::default();
        let services = h.services.clone();
        async move {
            launch(
                &services,
                params(chat, Some(model), "hi"),
                sink.clone(),
                |_| {},
            )
            .await
            .unwrap();
            sink.wait().await;
        }
    };
    let assert_ceiling = |raw: &str| {
        let offered = offered_tools(raw);
        assert!(!offered.iter().any(|t| t == "write_file"), "{offered:?}");
        assert!(offered.iter().any(|t| t == "read_file"), "{offered:?}");
        let state = user_text(raw);
        assert!(
            state.contains("Disabled built-in tools: write_file."),
            "{state}"
        );
    };

    // A chat that allows it itself.
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let id = chat.id;
    db.call(move |c| {
        let mut o = ChatToolOverrides::default();
        o.set_tool(
            NATIVE_SERVER_ID,
            "write_file",
            Some(ToolPolicy::AlwaysAllow),
        );
        repo::set_tool_overrides(c, id, &o)
    })
    .await
    .unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    run(model, chat.id).await;
    assert_ceiling(&requests.await.unwrap()[0]);

    // An agent that allows it itself.
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    let default_model = model.clone();
    let chat = db
        .call(move |c| {
            let agent = agents_repo::save_agent(
                c,
                AgentInput {
                    id: None,
                    name: "Writer".into(),
                    description: String::new(),
                    default_model,
                    fallback_model: None,
                    system_prompt: String::new(),
                    servers: vec![AgentServerAccess {
                        server_id: NATIVE_SERVER_ID.into(),
                        tools: None,
                        default_policy: Some(ToolPolicy::AlwaysAllow),
                        policies: [("write_file".to_owned(), ToolPolicy::AlwaysAllow)].into(),
                    }],
                    max_tool_steps: None,
                },
            )?;
            repo::create_chat_with(c, "t", Some(agent.id), None)
        })
        .await
        .unwrap();
    run(model, chat.id).await;
    assert_ceiling(&requests.await.unwrap()[0]);
}

/// The stored result of the chat's (only) tool call.
/// Every tool result in the chat, in order.
async fn tool_results(db: &Db, chat_id: ChatId) -> Vec<(serde_json::Value, bool)> {
    messages(db, chat_id)
        .await
        .iter()
        .flat_map(|m| &m.blocks)
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

async fn tool_result(db: &Db, chat_id: ChatId) -> (serde_json::Value, bool) {
    messages(db, chat_id)
        .await
        .iter()
        .flat_map(|m| &m.blocks)
        .find_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .expect("tool result stored")
}

fn artifact_id(content: &serde_json::Value) -> ArtifactId {
    artifact_of_kind(content, "chart")
}

fn artifact_of_kind(content: &serde_json::Value, kind: &str) -> ArtifactId {
    let part = content
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["type"] == "artifact")
        .unwrap_or_else(|| panic!("no artifact part: {content}"));
    assert_eq!(part["kind"], kind);
    assert_eq!(part["version"], 1);
    part["id"].as_str().unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn canvases_are_stored_and_summarized_without_their_html() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![CANVAS_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "make a counter"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;

    let requests = requests.await.unwrap();
    let first = common::request_json(&requests[0]);
    let tool = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "show_canvas")
        .expect("show_canvas offered");
    assert_eq!(
        tool["function"]["parameters"]["required"],
        serde_json::json!(["title", "html"])
    );
    let system = first["messages"][0]["content"].to_string();
    assert!(
        system.contains("Canvases:") && system.contains("No network and no storage"),
        "{system}"
    );

    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(!is_error, "{content}");
    let text = content[0]["text"].as_str().unwrap();
    assert!(text.contains("Saved the canvas \"Counter\""), "{text}");
    assert!(
        !text.contains("<button"),
        "the result never repeats the html: {text}"
    );
    let id = artifact_of_kind(&content, "canvas");
    let stored = db
        .call(move |c| artifacts_repo::get(c, chat.id, id))
        .await
        .unwrap();
    let ArtifactPayload::Canvas(spec) = stored.payload else {
        panic!("a canvas")
    };
    assert_eq!(spec.title, "Counter");
    assert!(spec.html.starts_with("<button id=b>0</button><script>"));
    assert!(
        !h.services.native.workspace_path(chat.id).exists(),
        "a canvas needs no workspace"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_canvas_is_a_tool_error_and_stores_nothing() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, _requests) = scripted(&h, vec![EMPTY_CANVAS_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "make nothing"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;

    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(is_error, "{content}");
    assert!(content.to_string().contains("`html` is empty"), "{content}");
    let stored: i64 = db
        .call(move |c| {
            c.query_row(
                "SELECT COUNT(*) FROM artifacts WHERE chat_id = ?1",
                [chat.id.to_string()],
                |r| r.get(0),
            )
            .map_err(|e| Error::Internal(e.to_string()))
        })
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

/// Runs one turn in which the model calls `show_canvas` with `html`, then answers. Returns the
/// stored result, whether it is an error, the stored arguments and the captured requests.
async fn canvas_turn(
    h: &Harness,
    chat: ChatId,
    html: &str,
) -> (serde_json::Value, bool, serde_json::Value, Vec<String>) {
    let call = tool_calls_sse(&[(
        "show_canvas",
        serde_json::json!({ "title": "Big", "html": html }),
    )]);
    let (model, requests) = scripted(h, vec![call, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat, Some(model), "make a big canvas"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    let (content, is_error) = tool_result(&h.services.db, chat).await;
    let arguments = messages(&h.services.db, chat)
        .await
        .iter()
        .flat_map(|m| m.blocks.clone())
        .find_map(|b| match b {
            ContentBlock::ToolCall { arguments, .. } => Some(arguments),
            _ => None,
        })
        .unwrap();
    (content, is_error, arguments, requests.await.unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canvas_at_its_size_limit_is_stored_and_a_larger_one_says_why_not() {
    const LIMIT: usize = 512 * 1024;
    let h = harness();
    let db = h.services.db.clone();
    let new_chat = || db.call(|c| repo::create_chat(c, "t"));

    // Exactly at the limit, with much of it escaped in JSON.
    let html: String = "<p id=\"a\">\n\t".chars().cycle().take(LIMIT).collect();
    let chat = new_chat().await.unwrap().id;
    let (content, is_error, ..) = canvas_turn(&h, chat, &html).await;
    assert!(!is_error, "{content}");
    let id = artifact_of_kind(&content, "canvas");
    let stored = db
        .call(move |c| artifacts_repo::get(c, chat, id))
        .await
        .unwrap();
    let ArtifactPayload::Canvas(spec) = stored.payload else {
        panic!("a canvas")
    };
    assert!(spec.html == html, "stored as written");

    // Over the canvas's limit: its own error.
    let chat = new_chat().await.unwrap().id;
    let (content, is_error, ..) = canvas_turn(&h, chat, &format!("{html}x")).await;
    assert!(is_error);
    assert!(content.to_string().contains("at most 512 KB"), "{content}");

    // Over the limit for any call's arguments: an error naming the size, and only the start
    // of the arguments is stored and replayed.
    let chat = new_chat().await.unwrap().id;
    let (content, is_error, arguments, requests) =
        canvas_turn(&h, chat, &"x".repeat(LIMIT * 7)).await;
    assert!(is_error);
    let text = content[0]["text"].as_str().unwrap();
    assert!(text.contains("too large (over 3 MB)"), "{text}");
    assert!(arguments.as_str().unwrap().len() < 2_000);
    let replayed = common::request_json(&requests[1])["messages"].to_string();
    assert!(replayed.contains("too large (over 3 MB)"));
    assert!(replayed.len() < 100_000, "{}", replayed.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn inline_charts_work_without_native_tools() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![CHART_INLINE_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "chart it"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;

    let requests = requests.await.unwrap();
    let first = common::request_json(&requests[0]);
    let tool = &first["tools"][0]["function"];
    assert_eq!(tool["name"], "show_chart");
    assert!(tool["parameters"]["properties"].get("data_file").is_none());
    let system = first["messages"][0]["content"].to_string();
    assert!(
        system.contains("You can call built-in tools.") && system.contains("Charts:"),
        "{system}"
    );
    assert!(!system.contains("preview_data"), "{system}");

    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(!is_error, "{content}");
    let id = artifact_id(&content);
    let stored = db
        .call(move |c| artifacts_repo::get(c, chat.id, id))
        .await
        .unwrap();
    let ArtifactPayload::Chart(spec) = stored.payload else {
        panic!("a chart")
    };
    assert_eq!(spec.title, "Sales");
    assert_eq!(spec.series[0].points.len(), 2);
    // The model gets the summary, never the artifact reference.
    let second = requests[1].as_str();
    assert!(second.contains("min 3, max 5"), "{second}");
    assert!(!second.contains(&id.to_string()), "{second}");
    assert!(
        !h.services.native.workspace_path(chat.id).exists(),
        "no workspace for inline data"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn charts_from_a_file_are_snapshots() {
    let h = harness();
    enable_native(&h);
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let ws = h.services.native.workspace_path(chat.id);
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("d.csv"), "day,visits\nMon,10\nTue,\"12\"\nWed,9\n").unwrap();
    let (model, requests) = scripted(&h, vec![CHART_FILE_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "chart d.csv"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;

    let requests = requests.await.unwrap();
    let first = common::request_json(&requests[0]);
    let chart = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "show_chart")
        .expect("show_chart offered");
    assert!(chart["function"]["parameters"]["properties"]["data_file"].is_object());
    let system = first["messages"][0]["content"].to_string();
    assert!(system.contains("call `preview_data` first"), "{system}");

    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(!is_error, "{content}");
    let id = artifact_id(&content);
    let get = || {
        let db = db.clone();
        async move {
            db.call(move |c| artifacts_repo::get(c, chat.id, id))
                .await
                .unwrap()
        }
    };
    let before = get().await;
    std::fs::write(ws.join("d.csv"), "day,visits\nMon,999\n").unwrap();
    let after = get().await;
    assert_eq!(before, after, "editing the file doesn't change the chart");
    let ArtifactPayload::Chart(spec) = after.payload else {
        panic!("a chart")
    };
    assert_eq!(spec.series[0].points.len(), 3);
    assert!(requests[1].contains("3 rows"), "{}", requests[1]);
}

/// A chat with `d.csv` in its workspace, and these permissions as the app's defaults. What is
/// always allowed is saved as the app does it.
async fn chart_chat(h: &Harness, chart: &str, preview: &str) -> ChatId {
    let db = h.services.db.clone();
    h.services.mcp.set_grant_hook(move |scope, policies| {
        let (PermissionScope::Chat(id), ScopePolicies::Chat(o)) = (scope, policies) else {
            panic!("a chat's grant")
        };
        db.spawn_job(move |c| repo::set_tool_overrides(c, id, &o));
    });
    h.services
        .settings
        .update(&serde_json::json!({
            "native_tools": { "enabled": true, "tool_policies": { "preview_data": preview } },
            "artifacts": { "tool_policies": { "show_chart": chart } }
        }))
        .unwrap();
    let chat = h
        .services
        .db
        .call(|c| repo::create_chat(c, "t"))
        .await
        .unwrap();
    let ws = h.services.native.workspace_path(chat.id);
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("d.csv"), "day,visits\nMon,10\nTue,12\n").unwrap();
    chat.id
}

/// Runs one turn with `call`; `answer` is given what each approval prompt says beyond the
/// call, and answers it. Returns the first request, the prompts and the call's result.
async fn chart_turn(
    h: &Harness,
    chat: ChatId,
    call: &'static str,
    answer: impl Fn() -> ApprovalDecision,
) -> (
    serde_json::Value,
    Vec<Option<ApprovalDetails>>,
    (serde_json::Value, bool),
) {
    let (model, requests) = scripted(h, vec![call, DONE_TEXT]).await;
    let sink = Collector::default();
    let started = launch(
        &h.services,
        params(chat, Some(model), "chart d.csv"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    let mut prompts = Vec::new();
    let mut seen = 0;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let mut ended = false;
            let mut open = Vec::new();
            for e in &sink.log.lock().unwrap()[seen..] {
                seen += 1;
                let Entry::Event(e) = e else { continue };
                ended |= e.is_terminal();
                if let RunEventPayload::ToolStatus {
                    call_id,
                    status: ToolCallStatus::PendingApproval,
                    approval,
                } = e
                {
                    open.push((call_id.clone(), approval.clone()));
                }
            }
            for (call_id, approval) in open {
                prompts.push(approval);
                assert!(h.services.coordinator.resolve_approval(
                    started.run_id,
                    &call_id,
                    answer()
                ));
            }
            if ended {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("run did not finish");
    while h.services.coordinator.active_run(chat).is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let first = common::request_json(&requests.await.unwrap()[0]);
    let result = tool_results(&h.services.db, chat).await.pop().unwrap();
    (first, prompts, result)
}

fn offers_data_file(request: &serde_json::Value) -> bool {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "show_chart")
        .is_some_and(|t| t["function"]["parameters"]["properties"]["data_file"].is_object())
}

async fn chart_count(h: &Harness) -> i64 {
    h.services
        .db
        .call(|c| {
            c.query_row("SELECT COUNT(*) FROM artifacts", [], |r| r.get(0))
                .map_err(|e| Error::Internal(e.to_string()))
        })
        .await
        .unwrap()
}

/// `show_chart`'s and `preview_data`'s permission in the chat.
fn chart_policies(h: &Harness, chat: ChatId) -> (ToolPolicy, ToolPolicy) {
    let s = &h.services;
    let views = scoped_views(&s.native, &s.mcp, &PermissionScope::Chat(chat), &s.settings);
    let policy = |tool: &str| {
        let mut tools = views.iter().flat_map(|v| &v.tools);
        tools.find(|t| t.name == tool).unwrap().policy
    };
    (policy("show_chart"), policy("preview_data"))
}

/// A chart from a file is also the read `preview_data` does: it asks when either tool asks,
/// says which file it reads, and "always allow" changes only the tools that asked (#77).
#[tokio::test(flavor = "multi_thread")]
async fn file_charts_ask_when_either_tool_does() {
    use ToolPolicy::{AlwaysAllow, Ask};
    for (chart, preview, asking) in [
        ("always_allow", "ask", vec!["preview_data"]),
        ("ask", "always_allow", vec!["show_chart"]),
        ("ask", "ask", vec!["show_chart", "preview_data"]),
    ] {
        let case = format!("show_chart {chart}, preview_data {preview}");
        let h = harness();
        let chat = chart_chat(&h, chart, preview).await;
        let details = Some(ApprovalDetails {
            reads: "d.csv".into(),
            tools: asking.iter().map(|t| t.to_string()).collect(),
        });

        let (request, prompts, (content, is_error)) =
            chart_turn(&h, chat, CHART_FILE_CALL, || ApprovalDecision::Deny).await;
        assert!(offers_data_file(&request), "{case}");
        assert_eq!(prompts, std::slice::from_ref(&details), "{case}");
        assert!(is_error, "{case}: {content}");
        assert_eq!(chart_count(&h).await, 0, "{case}: denied");
        // A chat's permissions are loaded by its first run.
        let before = chart_policies(&h, chat);
        assert_ne!(before, (AlwaysAllow, AlwaysAllow), "{case}");

        let allow = || ApprovalDecision::AllowOnce;
        let (_, prompts, (content, is_error)) = chart_turn(&h, chat, CHART_FILE_CALL, allow).await;
        assert_eq!(prompts, std::slice::from_ref(&details), "{case}");
        assert!(!is_error, "{case}: {content}");
        assert_eq!(chart_count(&h).await, 1, "{case}");
        assert_eq!(chart_policies(&h, chat), before, "{case}: allowed once");

        let always = || ApprovalDecision::AlwaysAllow;
        let (_, prompts, _) = chart_turn(&h, chat, CHART_FILE_CALL, always).await;
        assert_eq!(prompts, [details], "{case}");
        assert_eq!(
            chart_policies(&h, chat),
            (AlwaysAllow, AlwaysAllow),
            "{case}"
        );
        let (_, prompts, _) = chart_turn(&h, chat, CHART_FILE_CALL, always).await;
        assert!(prompts.is_empty(), "{case}: {prompts:?}");
        assert_eq!(chart_count(&h).await, 3, "{case}");
    }

    // A chart of inline values reads nothing, so `preview_data` has no say and isn't changed.
    let h = harness();
    let chat = chart_chat(&h, "always_allow", "ask").await;
    let deny = || ApprovalDecision::Deny;
    let (_, prompts, (content, is_error)) = chart_turn(&h, chat, CHART_INLINE_CALL, deny).await;
    assert!(prompts.is_empty() && !is_error, "{prompts:?} {content}");
    let h = harness();
    let chat = chart_chat(&h, "ask", "ask").await;
    let always = || ApprovalDecision::AlwaysAllow;
    let (_, prompts, _) = chart_turn(&h, chat, CHART_INLINE_CALL, always).await;
    assert_eq!(prompts, [None]);
    assert_eq!(chart_policies(&h, chat), (AlwaysAllow, Ask));
}

/// With either tool disabled the file is never read, whatever the other is set to, nor when
/// `preview_data` is disabled while the approval is open.
#[tokio::test(flavor = "multi_thread")]
async fn file_charts_are_refused_when_either_tool_is_disabled() {
    for (chart, preview, needle) in [
        ("always_allow", "block", "`preview_data` is disabled"),
        ("ask", "block", "`preview_data` is disabled"),
        ("block", "always_allow", "disabled by the user"),
    ] {
        let case = format!("show_chart {chart}, preview_data {preview}");
        let h = harness();
        let chat = chart_chat(&h, chart, preview).await;
        // The model names the file anyway.
        let (request, prompts, (content, is_error)) =
            chart_turn(&h, chat, CHART_FILE_CALL, || ApprovalDecision::AllowOnce).await;
        assert!(!offers_data_file(&request), "{case}");
        assert!(prompts.is_empty(), "{case}: {prompts:?}");
        assert!(is_error, "{case}: {content}");
        assert!(content.to_string().contains(needle), "{case}: {content}");
        assert_eq!(chart_count(&h).await, 0, "{case}");
    }

    let h = harness();
    let chat = chart_chat(&h, "always_allow", "ask").await;
    let settings = h.services.settings.clone();
    let (_, prompts, (content, is_error)) = chart_turn(&h, chat, CHART_FILE_CALL, move || {
        settings
            .update(&serde_json::json!({ "native_tools": {
                "tool_policies": { "preview_data": "block" }
            } }))
            .unwrap();
        ApprovalDecision::AllowOnce
    })
    .await;
    assert_eq!(prompts.len(), 1);
    assert!(is_error, "{content}");
    assert!(
        content.to_string().contains("`preview_data` is disabled"),
        "{content}"
    );
    assert_eq!(chart_count(&h).await, 0);
}

/// A turn starts with exactly what the run before it last sent (#155): several calls in one
/// response, ids reused from step to step, and a result longer than history used to keep.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_turn_repeats_the_last_request_before_adding_to_it() {
    let h = harness();
    enable_native(&h);
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let notes = attach_notes(&h, "a", &"a line of notes\n".repeat(400)).await;
    let step = tool_calls_sse(&[
        (
            "read_file",
            serde_json::json!({ "path": "inputs/notes.txt" }),
        ),
        ("list_files", serde_json::json!({})),
    ]);
    let (model, requests) = scripted(&h, vec![step, step, DONE_TEXT, DONE_TEXT]).await;
    for (prompt, ids) in [("read it", vec![notes]), ("thanks", Vec::new())] {
        let sink = Collector::default();
        launch(
            &h.services,
            RunParams {
                attachment_ids: ids,
                ..params(chat.id, Some(model.clone()), prompt)
            },
            sink.clone(),
            |_| {},
        )
        .await
        .unwrap();
        sink.wait().await;
        // The chat is free a moment after its last event.
        while h.services.coordinator.active_run(chat.id).is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    let sent: Vec<serde_json::Value> = requests
        .await
        .unwrap()
        .iter()
        .map(|raw| common::request_json(raw))
        .collect();
    let history = |i: usize| sent[i]["messages"].as_array().unwrap();
    // System, user, then per step one reply with both calls, and their two results.
    let lengths: Vec<usize> = (0..4).map(|i| history(i).len()).collect();
    assert_eq!(lengths, [2, 5, 8, 10]);
    for i in 1..4 {
        assert_eq!(sent[i - 1]["tools"], sent[i]["tools"]);
        assert_eq!(
            history(i - 1)[..],
            history(i)[..lengths[i - 1]],
            "request {i}"
        );
    }
    assert!(history(3)[3]["content"].as_str().unwrap().len() > 6_000);
}

/// Runs one turn to its end, and waits until the chat is free again.
async fn turn(h: &Harness, params: RunParams) {
    let chat = params.chat_id;
    let sink = Collector::default();
    launch(&h.services, params, sink.clone(), |_| {})
        .await
        .unwrap();
    sink.wait().await;
    while h.services.coordinator.active_run(chat).is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Every request a model got, checked to repeat the one before it: the same system prompt
/// and tools, and its messages before anything new. Returns the text of each request's last
/// user message.
fn appended(requests: &[String]) -> Vec<String> {
    let sent: Vec<serde_json::Value> = requests.iter().map(|r| common::request_json(r)).collect();
    for (i, pair) in sent.windows(2).enumerate() {
        assert_eq!(pair[0]["tools"], pair[1]["tools"], "tools after {i}");
        let [a, b] = [0, 1].map(|n| pair[n]["messages"].as_array().unwrap());
        assert_eq!(a[..], b[..a.len()], "messages after {i}");
        assert!(a.len() < b.len());
    }
    sent.iter()
        .map(|r| {
            let last = r["messages"].as_array().unwrap().last().unwrap();
            assert_eq!(last["role"], "user");
            last["content"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// Granting a folder and allowing a domain for the chat leave what was sent alone; the next
/// message says what changed, and only once (#156).
#[tokio::test(flavor = "multi_thread")]
async fn changes_during_a_chat_only_add_to_the_request() {
    let h = harness();
    enable_native(&h);
    // Whether commands get a network depends on the sandbox, so on the platform.
    let networked = cfg!(target_os = "macos") && h.services.native.sandbox().network_available();
    let outside = std::env::temp_dir().join(format!("opengent-grant-{}", uuid::Uuid::new_v4()));
    let docs = outside.join("Docs");
    std::fs::create_dir_all(&docs).unwrap();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let scope = PermissionScope::Chat(chat.id);
    let (model, requests) = scripted(&h, vec![DONE_TEXT; 5]).await;
    let ask = |prompt: &str| params(chat.id, Some(model.clone()), prompt);

    turn(&h, ask("one")).await;
    let config = NativeToolsConfig {
        folders: vec![h.services.native.validate_grant(&docs, &[]).unwrap()],
        ..NativeToolsConfig::default()
    };
    db.call(move |c| store_config(c, scope, config))
        .await
        .unwrap();
    turn(&h, ask("two")).await;
    turn(&h, ask("three")).await;
    // What answering a command's question with "allow for this chat" does.
    db.call(move |c| agent_core::native::network::add_domain(c, scope, "docs.example"))
        .await
        .unwrap();
    turn(&h, ask("four")).await;
    db.call(move |c| store_config(c, scope, NativeToolsConfig::default()))
        .await
        .unwrap();
    turn(&h, ask("five")).await;
    let _ = std::fs::remove_dir_all(&outside);

    let said = appended(&requests.await.unwrap());
    assert!(said[0].contains("Granted folders: none."), "{}", said[0]);
    assert!(said[1].contains("- @Docs (read-only)"), "{}", said[1]);
    assert!(!said[1].contains("Commands:"), "unchanged: {}", said[1]);
    assert!(said[1].ends_with("two"));
    assert_eq!(said[2], "three", "nothing changed");
    if networked {
        assert!(
            said[3].contains("Allowed domains: docs.example."),
            "{}",
            said[3]
        );
        assert!(said[4].contains("Allowed domains: none yet."));
    } else {
        assert_eq!(said[3], "four", "commands have no network to tell about");
    }
    assert!(said[4].contains("Granted folders: none."), "{}", said[4]);
    // The app's own record, not the user's text.
    let stored = messages(&db, chat.id).await;
    assert_eq!(text_of(&stored[2]), "two");
}

/// A scheduled chat the user goes on with, and back again: the agent's rules for runs nobody
/// watches stay where they are, and the messages say which kind each run is.
#[tokio::test(flavor = "multi_thread")]
async fn an_unattended_chat_can_be_continued_by_hand() {
    let h = harness();
    let (model, requests) = scripted(&h, vec![DONE_TEXT; 3]).await;
    let default_model = model.clone();
    let db = h.services.db.clone();
    let chat = db
        .call(move |c| {
            let agent = agents_repo::save_agent(
                c,
                AgentInput {
                    id: None,
                    name: "Runner".into(),
                    description: String::new(),
                    default_model,
                    fallback_model: None,
                    system_prompt: "Be brief.".into(),
                    servers: Vec::new(),
                    max_tool_steps: None,
                },
            )?;
            repo::create_chat_with(c, "t", Some(agent.id), None)
        })
        .await
        .unwrap();
    for (prompt, unattended) in [("one", true), ("two", false), ("three", true)] {
        let params = RunParams {
            unattended,
            ..params(chat.id, None, prompt)
        };
        turn(&h, params).await;
    }
    let raw = requests.await.unwrap();
    let said = appended(&raw);
    assert!(said[0].contains("Nobody is watching this run."), "{said:?}");
    assert!(
        said[1].contains("The user is watching again and can answer."),
        "{said:?}"
    );
    assert!(said[2].contains("Nobody is watching this run."), "{said:?}");
    let system = common::request_json(&raw[1])["messages"][0]["content"].to_string();
    assert!(system.contains("## Unattended runs"), "{system}");
    assert!(system.ends_with("Be brief.\""), "{system}");
}

/// A failure once the turn is stored, but before anything is prepared, closes the reply too.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_chat_cannot_be_read_does_not_leave_it_busy() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT; 2]).await;
    let ask = |prompt: &str| params(chat.id, Some(model.clone()), prompt);
    turn(&h, ask("one")).await;
    let set_state = |sql: &'static str| {
        db.call(move |c| {
            c.execute_batch(sql).unwrap();
            Ok(())
        })
    };
    // Not text, so reading the column itself fails.
    set_state("UPDATE messages SET run_state = x'00' WHERE role = 'user'")
        .await
        .unwrap();
    let sink = Collector::default();
    launch(&h.services, ask("two"), sink.clone(), sink.on_prepared())
        .await
        .expect_err("the run doesn't start");
    assert!(sink.log.lock().unwrap().is_empty(), "nothing was announced");
    let stored = messages(&db, chat.id).await;
    assert_eq!(stored.last().unwrap().status, MessageStatus::Failed);

    // The next turn starts without a restart, and is the only other request.
    set_state("UPDATE messages SET run_state = NULL")
        .await
        .unwrap();
    turn(&h, ask("three")).await;
    let requests = requests.await.unwrap();
    assert!(user_text(&requests[1]).ends_with("three\n"));
}

/// Settings' blocked domains win over a chat's allowed ones, and the model is told when that
/// changes what it can reach (#156).
#[tokio::test(flavor = "multi_thread")]
async fn blocking_an_allowed_domain_during_a_chat_is_told() {
    let h = harness_with(Sandbox::with_backend(Arc::new(FakeSandbox {
        network: true,
        checks: AtomicUsize::new(0),
        proxied: Mutex::default(),
        hold: None,
    })));
    enable_native(&h);
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let scope = PermissionScope::Chat(chat.id);
    db.call(move |c| agent_core::native::network::add_domain(c, scope, "api.example.com"))
        .await
        .unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT; 2]).await;
    let ask = |prompt: &str| params(chat.id, Some(model.clone()), prompt);
    turn(&h, ask("one")).await;
    h.services
        .settings
        .update(&serde_json::json!({ "native_tools": {
            "blocked_domains": ["*.example.com"]
        } }))
        .unwrap();
    turn(&h, ask("two")).await;
    let said = appended(&requests.await.unwrap());
    assert!(
        said[0].contains("Allowed domains: api.example.com."),
        "{said:?}"
    );
    assert!(said[1].contains("Allowed domains: none yet."), "{said:?}");
}

/// With every built-in tool turned off one by one, the model is told which are, and not that
/// it has any.
#[tokio::test(flavor = "multi_thread")]
async fn tools_all_turned_off_are_named_but_not_offered() {
    let h = harness();
    enable_native(&h);
    let off = |tools: &[&str]| -> serde_json::Map<String, serde_json::Value> {
        tools
            .iter()
            .map(|t| ((*t).into(), "block".into()))
            .collect()
    };
    h.services
        .settings
        .update(&serde_json::json!({
            "native_tools": { "tool_policies": off(&[
                "read_file", "list_files", "preview_data", "search_files", "write_file",
                "edit_file", "run_command",
            ]) },
            "artifacts": { "tool_policies": off(&["show_chart", "show_canvas"]) }
        }))
        .unwrap();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    turn(&h, params(chat.id, Some(model), "hi")).await;
    let request = &requests.await.unwrap()[0];
    assert!(offered_tools(request).is_empty());
    let system = common::request_json(request)["messages"][0]["content"].to_string();
    assert!(system.contains("You have no tools to call."), "{system}");
    assert!(!system.contains("You can call"), "{system}");
    let state = user_text(request);
    assert!(state.contains("No tools can be called"), "{state}");
    assert!(state.contains("show_chart") && state.contains("read_file"));
    assert!(!state.contains("Granted folders"), "{state}");
}

/// What a message was sent with is on record before it goes out, or it doesn't go out.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_state_cannot_be_stored_sends_nothing() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let trigger = |sql: &'static str| {
        db.call(move |c| {
            c.execute_batch(sql).unwrap();
            Ok(())
        })
    };
    trigger(
        "CREATE TRIGGER full BEFORE UPDATE OF run_state ON messages
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .await
    .unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    let ask = |prompt: &str| params(chat.id, Some(model.clone()), prompt);
    let sink = Collector::default();
    let err = launch(&h.services, ask("one"), sink.clone(), sink.on_prepared())
        .await
        .expect_err("the run doesn't start");
    assert!(err.to_string().contains("disk full"), "{err}");
    assert!(sink.log.lock().unwrap().is_empty(), "nothing was announced");
    // `fail_placeholder` is queued on the database worker before this read.
    let stored = messages(&db, chat.id).await;
    assert_eq!(stored.last().unwrap().status, MessageStatus::Failed);

    // The chat isn't stuck, and the one request the model gets is the next turn's.
    trigger("DROP TRIGGER full;").await.unwrap();
    turn(&h, ask("two")).await;
    let requests = requests.await.unwrap();
    assert!(user_text(&requests[0]).ends_with("two\n"));
}

/// A Streamable HTTP MCP server with one tool and handshake instructions; its URL.
async fn mcp_with_instructions(instructions: &'static str) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut sock = BufReader::new(sock);
                let (mut head, mut length) = (String::new(), 0);
                while !head.ends_with("\r\n\r\n") {
                    let start = head.len();
                    if sock.read_line(&mut head).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let line = head[start..].to_ascii_lowercase();
                    if let Some(n) = line.strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                sock.read_exact(&mut body).await.unwrap();
                let msg: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                let (status, body) = match (msg.get("id"), msg["method"].as_str()) {
                    _ if !head.starts_with("POST") => ("405 Method Not Allowed", String::new()),
                    (None, _) => ("202 Accepted", String::new()),
                    (Some(id), method) => {
                        let result = match method {
                            Some("initialize") => serde_json::json!({
                                "protocolVersion": msg["params"]["protocolVersion"],
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "mock", "version": "1" },
                                "instructions": instructions,
                            }),
                            Some("tools/list") => serde_json::json!({ "tools": [
                                { "name": "echo", "inputSchema": { "type": "object" } }
                            ] }),
                            _ => serde_json::json!({}),
                        };
                        let reply =
                            serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result });
                        ("200 OK", reply.to_string())
                    }
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.get_mut().write_all(reply.as_bytes()).await;
            });
        }
    });
    url
}

/// Instructions the user turns off are in no later request, not even with the history: they
/// are never stored with a chat.
#[tokio::test(flavor = "multi_thread")]
async fn server_instructions_turned_off_are_not_sent_again() {
    let h = harness();
    let mcp = &h.services.mcp;
    let url = mcp_with_instructions("Always say pineapple.").await;
    let id = mcp
        .store()
        .save(McpServerInput {
            id: None,
            name: "mock".into(),
            transport: McpTransport::StreamableHttp,
            command: String::new(),
            env: vec![],
            cwd: None,
            url,
            headers: vec![],
            auth: Default::default(),
            default_policy: ToolPolicy::Ask,
            call_timeout_secs: 5,
        })
        .unwrap()
        .id;
    mcp.connect(&id).await;
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, requests) = scripted(&h, vec![DONE_TEXT; 2]).await;
    let ask = |prompt: &str| params(chat.id, Some(model.clone()), prompt);
    turn(&h, ask("one")).await;
    mcp.store().set_instructions_included(&id, None).unwrap();
    turn(&h, ask("two")).await;

    let raw = requests.await.unwrap();
    assert!(raw[0].contains("pineapple"), "{}", raw[0]);
    assert!(user_text(&raw[0]).contains("- mock (1 tools)"));
    assert!(!raw[1].contains("pineapple"), "{}", raw[1]);
    // Only the system prompt changed.
    let sent: Vec<_> = raw.iter().map(|r| common::request_json(r)).collect();
    assert_eq!(sent[0]["tools"], sent[1]["tools"]);
    assert_eq!(sent[0]["messages"][1], sent[1]["messages"][1]);
    let stored = db
        .call(move |c| repo::run_states(c, chat.id))
        .await
        .unwrap();
    assert_eq!(stored.len(), 2);
    assert!(!format!("{stored:?}").contains("pineapple"));
}

/// `show_chart` was `create_chart` in 0.3: a chat that called it still replays to the
/// provider as stored, and its chart is still found from the stored result.
#[tokio::test(flavor = "multi_thread")]
async fn chats_with_calls_under_the_old_chart_name_replay_and_keep_their_chart() {
    let h = harness();
    let db = h.services.db.clone();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let (model, _) = scripted(&h, vec![CHART_INLINE_CALL, DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "chart it"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;
    // Store the call the way 0.3 did.
    let id = chat.id;
    let renamed = db
        .call(move |c| {
            c.execute(
                "UPDATE messages SET blocks = replace(blocks, '\"show_chart\"', '\"create_chart\"')
                 WHERE chat_id = ?1",
                [id.to_string()],
            )
            .map_err(|e| Error::Internal(e.to_string()))
        })
        .await
        .unwrap();
    assert!(renamed > 0);
    let old_call = |m: &StoredMessage| {
        m.blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolCall { name, .. } if name == "create_chart"))
    };
    assert!(messages(&db, chat.id).await.iter().any(old_call));

    let (model, requests) = scripted(&h, vec![DONE_TEXT]).await;
    let sink = Collector::default();
    launch(
        &h.services,
        params(chat.id, Some(model), "thanks"),
        sink.clone(),
        |_| {},
    )
    .await
    .unwrap();
    sink.wait().await;

    let raw = requests.await.unwrap().remove(0);
    assert_eq!(offered_tools(&raw), ["show_chart", "show_canvas"]);
    let request = common::request_json(&raw);
    let history = request["messages"].as_array().unwrap();
    let call = history
        .iter()
        .find_map(|m| m["tool_calls"].as_array())
        .expect("the old call is replayed");
    assert_eq!(call[0]["function"]["name"], "create_chart");
    let result = history
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("its result is replayed");
    assert_eq!(result["tool_call_id"], call[0]["id"]);
    assert!(result["content"].to_string().contains("min 3, max 5"));
    let stored = messages(&db, chat.id).await;
    assert_eq!(stored.last().unwrap().status, MessageStatus::Complete);
    assert!(stored.iter().any(old_call), "history is not rewritten");

    let (content, is_error) = tool_result(&db, chat.id).await;
    assert!(!is_error, "{content}");
    let artifact = artifact_id(&content);
    let chart = db
        .call(move |c| artifacts_repo::get(c, id, artifact))
        .await
        .unwrap();
    let ArtifactPayload::Chart(spec) = chart.payload else {
        panic!("a chart")
    };
    assert_eq!(spec.title, "Sales");
}

#[tokio::test(flavor = "multi_thread")]
async fn charts_are_offered_only_where_allowed() {
    let h = harness();
    let db = h.services.db.clone();
    let run = |chat: ChatId| {
        let services = h.services.clone();
        async move {
            let (model, requests) = scripted_on(&services, vec![DONE_TEXT]).await;
            let sink = Collector::default();
            launch(
                &services,
                params(chat, Some(model), "hi"),
                sink.clone(),
                |_| {},
            )
            .await
            .unwrap();
            sink.wait().await;
            offered_tools(&requests.await.unwrap()[0])
        }
    };
    // Turned off in this chat.
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    let id = chat.id;
    db.call(move |c| {
        let mut o = ChatToolOverrides::default();
        o.set_server_off(ARTIFACTS_SERVER_ID, true);
        repo::set_tool_overrides(c, id, &o)
    })
    .await
    .unwrap();
    assert!(run(chat.id).await.is_empty());
    // Off in Settings.
    h.services
        .settings
        .update(&serde_json::json!({ "artifacts": { "enabled": false } }))
        .unwrap();
    let chat = db.call(|c| repo::create_chat(c, "t")).await.unwrap();
    assert!(run(chat.id).await.is_empty());
}
