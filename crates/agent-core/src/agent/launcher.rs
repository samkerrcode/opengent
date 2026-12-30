//! The single run entry point for every host (desktop chats, schedules, CLI, SDK).
//!
//! `launch` validates the turn, resolves the chat's agent or the caller's model, gates and
//! loads attachments, stores the user turn and the assistant placeholder, installs the
//! run's permission scope, compiles the request and hands it to the coordinator. Hosts
//! supply only already-created services (`RunServices`) and an event sink; opening the
//! database, loading stores, connecting MCP servers and owning the runtime stay with them.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use ts_rs::TS;

use super::attachment_forms::{self, File, Form};
use super::context::{
    self, AgentPrompt, AttachmentContent, AttachmentContents, InputPaths, PromptProfile,
    SystemParts, ToolContext,
};
use super::environment::{EnvContext, Environment};
use super::run_state::{RunState, SentState};
use super::tools::result_cap_for;
use super::{
    toolset, FallbackModel, RunAsks, RunCoordinator, RunRecorder, RunRequest, RunSink, WithoutTools,
};
use crate::agents::ModelRef;
use crate::domain::{ChatId, ContentBlock, RunId, SentForm};
use crate::mcp::{McpManager, PermissionScope, ScopePolicies};
use crate::native::network::RunNetwork;
use crate::native::{BuiltinHost, NativeTools};
use crate::providers::registry::ProviderStore;
use crate::settings::{resolve_tool_steps, SettingsStore};
use crate::storage::agents as agents_repo;
use crate::storage::chats as repo;
use crate::storage::{AttachmentKind, AttachmentStore, ChatSummary, Db, StoredMessage};
use crate::{Error, Result};

/// Hard cap on a single user prompt; larger inputs go through attachments.
pub const MAX_PROMPT_CHARS: usize = 64 * 1024;
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 20;
/// The user turn that continues a reply stopped at the tool step limit (the app's Continue
/// button sends the same text: `CONTINUE_PROMPT` in `src/features/chat/chat-store.svelte.ts`).
pub const CONTINUE_PROMPT: &str = "Continue the task.";

/// Already-created handles a run needs, assembled once per process by the host. Cheap to
/// clone; every field is a shared handle.
#[derive(Clone)]
pub struct RunServices {
    pub db: Db,
    pub providers: Arc<ProviderStore>,
    pub attachments: Arc<AttachmentStore>,
    pub mcp: Arc<McpManager>,
    pub coordinator: Arc<RunCoordinator>,
    /// App-wide settings (`settings.json`), read once per launch.
    pub settings: Arc<SettingsStore>,
    /// Built-in file tools: workspaces and folder checks.
    pub native: Arc<NativeTools>,
}

/// Inputs to `launch`. Rust-only: never exported to the webview.
pub struct RunParams {
    pub chat_id: ChatId,
    /// Provider + model for plain chats; ignored for agent chats.
    pub model: Option<ModelRef>,
    pub prompt: String,
    pub attachment_ids: Vec<String>,
    /// Those of `attachment_ids` the user wants sent themselves, as far as they fit, where a
    /// large text file would otherwise go as a preview (`attachment_forms`).
    pub send_in_full: Vec<String>,
    pub replace_from: Option<String>,
    /// Started by a schedule (nobody is watching).
    pub unattended: bool,
    /// Someone can answer questions a tool call asks while it runs (may a command reach a
    /// domain no rule allows). False for unattended runs and for runs with nobody at a
    /// terminal; such runs get only what the rules allow.
    pub can_ask: bool,
    /// Total time the run may take (`RunRequest::time_limit`). Schedules pass
    /// `GeneralSettings::scheduled_run_limit`; `None` for every other run.
    pub time_limit: Option<Duration>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct RunStarted {
    pub run_id: RunId,
    /// The chat after the user turn was stored (title, agent, counts).
    pub chat: ChatSummary,
    pub user_message: StoredMessage,
    pub assistant_message: StoredMessage,
}

/// Runs file- or CPU-bound work off the async runtime and off the database worker.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| Error::Internal(e.to_string()))?
}

/// Persists the user turn, creates the assistant placeholder, compiles context from stored
/// history and starts streaming. If `replace_from` is set (retry), that message and everything
/// after it is removed first. Agent chats ignore `params.model`: their models, tools and
/// prompt come from the stored agent. `on_prepared` runs after the turn is stored and right
/// before streaming starts (the scheduler announces the run there so the UI sees it before
/// its first event).
///
/// Must be awaited inside a Tokio runtime (blocking reads use `tokio::task::spawn_blocking`).
///
/// The sequence — validate → in-process busy check → resolve agent/provider/attachments →
/// one write transaction (busy check against the database, truncate, user turn,
/// placeholder) → compile → `set_scope` → `on_prepared` → `start_with_id`. The database
/// check makes "one run per chat" hold across processes sharing the data root and between
/// concurrent launches in one process: of two launches for a chat, the later one gets
/// `RunBusy` before anything is stored. `Completed` means the final write was queued on the
/// database worker, not that it succeeded; a host that needs the outcome reads the stored
/// status after the terminal event.
pub async fn launch<S: RunSink>(
    services: &RunServices,
    params: RunParams,
    sink: S,
    on_prepared: impl FnOnce(&RunStarted) + Send,
) -> Result<RunStarted> {
    let RunParams {
        chat_id,
        model: selection,
        prompt,
        attachment_ids,
        send_in_full,
        replace_from,
        unattended,
        can_ask,
        time_limit,
    } = params;
    let prompt = prompt.trim().to_owned();
    if prompt.is_empty() && attachment_ids.is_empty() {
        return Err(Error::InvalidInput("prompt is empty".into()));
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(Error::InvalidInput(format!(
            "prompt exceeds {MAX_PROMPT_CHARS} characters"
        )));
    }
    if attachment_ids.len() > MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(Error::InvalidInput("too many attachments".into()));
    }
    if services.coordinator.active_run(chat_id).is_some() {
        return Err(Error::RunBusy);
    }
    // Read once: a change applies to runs started after it.
    let settings = services.settings.get();
    let share_environment = settings.general.share_environment;
    let global_tool_steps = settings.general.max_tool_steps;

    // Rust owns agent configuration: an agent chat's models, tools and prompt are read from
    // the database, never taken from the caller.
    // Tool permissions and native tool folders come from the agent, or for plain chats from
    // the chat itself.
    let (agent, chat_overrides, native_config) = services
        .db
        .call(move |c| {
            let agent = repo::get_summary(c, chat_id)?
                .agent_id
                .map(|a| agents_repo::get_agent(c, a))
                .transpose()?;
            Ok(match agent {
                Some(a) => {
                    let native = a.native_tools.clone();
                    (Some(a), None, native)
                }
                None => (
                    None,
                    Some(repo::get_tool_overrides(c, chat_id)?),
                    repo::get_native_tools(c, chat_id)?.unwrap_or_default(),
                ),
            })
        })
        .await?;
    let (provider_id, model) = match &agent {
        Some(a) => (
            a.default_model.provider_id.clone(),
            a.default_model.model.clone(),
        ),
        None => selection
            .map(|m| (m.provider_id, m.model.trim().to_owned()))
            .filter(|(_, m)| !m.is_empty())
            .ok_or_else(|| Error::InvalidInput("choose a model first".into()))?,
    };
    let missing_provider = |e: Error| {
        match (&agent, e) {
        (Some(a), Error::NotFound(_)) => Error::InvalidInput(format!(
            "the model provider for agent \"{}\" was removed — edit the agent to choose another model",
            a.name
        )),
        (_, e) => e,
    }
    };

    let provider = services
        .providers
        .build(&provider_id)
        .map_err(missing_provider)?;
    // capabilities_for resolves the context window per provider+model:
    // per-model override → provider default → discovered → adapter-declared.
    let caps = services
        .providers
        .capabilities_for(&provider_id, &model)
        .map_err(missing_provider)?;
    let mut context_window = caps.context_window;
    let mut notices = Vec::new();

    // Agent fallback: resolved up front so a broken fallback is reported, not discovered
    // mid-failure. The request is compiled to fit the smaller of the two windows. Tools follow
    // the primary model; a fallback that takes none drops them when the run switches to it.
    let mut fallback = None;
    let mut fallback_takes_tools = true;
    if let Some(fb) = agent.as_ref().and_then(|a| a.fallback_model.clone()) {
        let resolved = services.providers.build(&fb.provider_id).and_then(|p| {
            Ok((
                p,
                services
                    .providers
                    .capabilities_for(&fb.provider_id, &fb.model)?,
            ))
        });
        match resolved {
            Ok((p, fb_caps)) => {
                context_window = Some(
                    context_window
                        .unwrap_or(context::DEFAULT_CONTEXT_TOKENS)
                        .min(
                            fb_caps
                                .context_window
                                .unwrap_or(context::DEFAULT_CONTEXT_TOKENS),
                        ),
                );
                fallback_takes_tools = fb_caps.tools;
                fallback = Some(FallbackModel {
                    provider: p,
                    provider_id: fb.provider_id,
                    model: fb.model,
                    without_tools: None,
                });
            }
            Err(e) => notices.push(format!("The fallback model is unavailable ({e}).")),
        }
    }
    let run_id = RunId::new();

    // Attachments are resolved in two steps each: what to read comes from the database,
    // the bytes are read and base64-encoded on a blocking thread. Page images make these
    // reads far too large for the single database worker.
    // This turn's attachments first, so nothing is stored if one is unusable or unreadable.
    let store = services.attachments.clone();
    let (ids, gate) = (attachment_ids.clone(), caps.clone());
    let sources = services
        .db
        .call(move |conn| {
            ids.iter()
                .map(|id| {
                    let meta = store
                        .get(conn, id)?
                        .ok_or_else(|| Error::NotFound(format!("attachment {id}")))?;
                    // The authority on what a model can be sent; the UI only mirrors it.
                    if let Some(reason) = meta.unusable_reason(&gate) {
                        return Err(Error::InvalidInput(format!("{}: {reason}", meta.name)));
                    }
                    store.source(conn, meta, gate.images)
                })
                .collect::<Result<Vec<_>>>()
        })
        .await?;
    let mut contents = HashMap::new();
    let mut blocks = Vec::new();
    if !sources.is_empty() {
        let store = services.attachments.clone();
        let loaded = blocking(move || {
            sources
                .into_iter()
                .map(|s| Ok((store.load_content(&s)?, s.meta)))
                .collect::<Result<Vec<_>>>()
        })
        .await?;
        for (content, meta) in loaded {
            contents.insert(meta.id.clone(), content);
            let pages_rendered =
                (meta.kind() == AttachmentKind::Pdf).then_some(meta.pages_rendered);
            blocks.push(ContentBlock::Attachment {
                send_in_full: send_in_full.contains(&meta.id),
                id: meta.id,
                name: meta.name,
                mime: meta.mime,
                char_count: meta.char_count,
                page_count: meta.page_count,
                pages_rendered,
                // Decided once the run's tools are known.
                sent: None,
            });
        }
    }
    if !prompt.is_empty() {
        blocks.push(ContentBlock::Text { text: prompt });
    }

    // One database round trip: store the turn (`start_turn`: busy check, retry truncation,
    // user turn, placeholder — one write transaction) and load everything needed to compile
    // the request.
    let store = services.attachments.clone();
    let (pid, mdl) = (provider_id.clone(), model.clone());
    let native_enabled = settings.native_tools.enabled;
    let images = caps.images;
    let prepared = services
        .db
        .call(move |conn| {
            let (user_id, assistant_id) = repo::start_turn(
                conn,
                chat_id,
                replace_from.as_deref(),
                &blocks,
                &attachment_ids,
                run_id,
                &pid,
                &mdl,
            )?;
            // The placeholder exists from here on: a failure must close it, or the chat would
            // report busy (`start_turn`) until the next startup recovery.
            let load = || -> Result<_> {
                let messages = repo::list_messages(conn, chat_id)?;
                let states = repo::run_states(conn, chat_id)?;
                // Attachment payloads for earlier turns too, so history stays coherent.
                let mut seen: HashSet<&str> = attachment_ids.iter().map(String::as_str).collect();
                let mut earlier = Vec::new();
                for m in &messages {
                    for b in &m.blocks {
                        // A preview is stored with its message: the file isn't needed.
                        if let ContentBlock::Attachment {
                            sent: Some(SentForm::Preview { .. }),
                            ..
                        } = b
                        {
                            continue;
                        }
                        if let ContentBlock::Attachment { id, .. } = b {
                            if seen.insert(id) {
                                if let Some(meta) = store.get(conn, id)? {
                                    earlier.push(store.source(conn, meta, images)?);
                                }
                            }
                        }
                    }
                }
                let chat = repo::get_summary(conn, chat_id)?;
                // Copied into the native tool workspace before the first request; not needed
                // when the native tools are off for this run.
                let inputs = if native_enabled {
                    store.for_chat(conn, chat_id)?
                } else {
                    Vec::new()
                };
                Ok((messages, states, earlier, chat, inputs))
            };
            match load() {
                Ok(loaded) => Ok((user_id, assistant_id, loaded)),
                Err(e) => {
                    if let Err(error) = close_placeholder(conn, &assistant_id, &e.to_string()) {
                        tracing::error!(%error, "a reply that never started couldn't be closed");
                    }
                    Err(e)
                }
            }
        })
        .await?;
    let (user_id, assistant_id, (messages, mut states, earlier, chat, inputs)) = prepared;
    // A failure still has to close the placeholder.
    let fail = |e: Error| {
        fail_placeholder(&services.db, &assistant_id, &e);
        e
    };
    if !earlier.is_empty() {
        let store = services.attachments.clone();
        // Best effort: an earlier attachment that can no longer be read is sent as
        // "unavailable" rather than failing the new turn.
        let loaded = blocking(move || {
            Ok(earlier
                .into_iter()
                .filter_map(|s| Some((s.meta.id.clone(), store.load_content(&s).ok()?)))
                .collect::<Vec<_>>())
        })
        .await
        .map_err(fail)?;
        contents.extend(loaded);
    }

    let mut user_message = messages
        .iter()
        .find(|m| m.id == user_id)
        .cloned()
        .ok_or_else(|| fail(Error::Internal("user message vanished".into())))?;
    let assistant_message = messages
        .iter()
        .find(|m| m.id == assistant_id)
        .cloned()
        .ok_or_else(|| fail(Error::Internal("assistant message vanished".into())))?;

    // History = everything complete/interrupted before the placeholder, as domain messages.
    let stored: Vec<&StoredMessage> = messages
        .iter()
        .filter(|m| m.id != assistant_id && !m.blocks.is_empty())
        .collect();
    let mut history: Vec<_> = stored.iter().map(|m| m.to_message()).collect();
    // Off means nothing is collected. Stamps use the OS zone's rules at each message's
    // instant, like schedules.
    let env = if share_environment {
        let environment = blocking(|| Ok(Environment::detect())).await.map_err(fail)?;
        EnvContext::new(
            &environment,
            stored.iter().map(|m| m.created_at),
            &chrono::Local,
        )
    } else {
        EnvContext::default()
    };
    // Provider state only replays to its own protocol family; drop the rest before
    // budgeting so it costs neither tokens nor request bytes.
    let families: Vec<&str> = [
        provider.family(),
        fallback.as_ref().and_then(|f| f.provider.family()),
    ]
    .into_iter()
    .flatten()
    .collect();
    context::retain_opaque_for(&mut history, &families);

    // Tool snapshot: catalog from connected servers (skipped when the model can't call
    // tools), the system-prompt section, and a token reservation for the definitions.
    // The run's permission scope (agent or chat) decides which tools it sees and their
    // policies; it stays installed so dispatch re-checks it on every call.
    let mut tool_ctx = ToolContext::default();
    let mut run_tools = None;
    // The model can get at the rest of a file it isn't sent whole.
    let mut can_read_files = false;
    let mut run_state = RunState {
        // Only agents are told: their prompt says what to do about it.
        unattended: unattended && agent.is_some(),
        tools: None,
    };
    // Questions tool calls put to the user (may a command reach a domain); a run nobody
    // can answer has none.
    let (asks, ask_inbox) = if unattended || !can_ask {
        (RunAsks::unattended(), None)
    } else {
        let (asks, inbox) = RunAsks::interactive();
        (asks, Some(inbox))
    };
    let (scope, policies) = match (&agent, chat_overrides) {
        (Some(a), _) => (PermissionScope::Agent(a.id), a.scope_policies()),
        (None, o) => (
            PermissionScope::Chat(chat_id),
            ScopePolicies::Chat(o.unwrap_or_default()),
        ),
    };
    services.mcp.set_scope(scope, policies);
    if caps.tools {
        let window = context_window.unwrap_or(context::DEFAULT_CONTEXT_TOKENS);
        // Built-ins: folders are re-checked now; one that no longer passes is left out.
        let native_ready = settings.native_tools.enabled;
        let builtin = if native_ready || settings.artifacts.enabled {
            let domains = native_config.domains.clone();
            let folders = if native_ready {
                let native = services.native.clone();
                let (folders, dropped) = blocking(move || {
                    // Probed here, off the runtime: the tool catalog reads it. Not its
                    // network: that waits for a command that would use it.
                    native.sandbox().probe();
                    Ok(native.roots_for(&native_config))
                })
                .await
                .map_err(fail)?;
                notices.extend(dropped);
                folders
            } else {
                Vec::new()
            };
            let network = RunNetwork::new(
                services.settings.clone(),
                services.db.clone(),
                scope,
                asks,
                domains,
            );
            Some(BuiltinHost::new(
                services.native.clone(),
                services.attachments.clone(),
                services.db.clone(),
                services.settings.clone(),
                services.mcp.clone(),
                chat_id,
                scope,
                native_ready,
                folders,
                inputs,
                result_cap_for(window),
                network,
            ))
        } else {
            None
        };
        let placer = builtin.clone();
        if let Some(prepared) = toolset::prepare(&services.mcp, builtin, &history, window, scope) {
            // Copied now, not on the first tool call, so each attachment's tag can show
            // where its file is.
            if let Some(host) = placer.filter(|_| prepared.native) {
                tool_ctx.input_paths = host.place_inputs().await;
            }
            can_read_files =
                fallback_takes_tools && prepared.can_read_files(can_ask && !unattended);
            tool_ctx.definition_tokens = prepared.definition_tokens;
            tool_ctx.prompt = prepared.prompt;
            tool_ctx.server_instructions = prepared.server_instructions;
            run_state.tools = Some(prepared.state);
            run_tools = Some(prepared.tools);
        }
    }

    // Stored before the request goes out: later turns repeat what this one said from it.
    let sent = SentState::new(run_state, tool_ctx.definition_tokens);
    states.insert(user_id.clone(), sent.clone());
    tool_ctx.sent = stored.iter().map(|m| states.remove(&m.id)).collect();
    let profile = match &agent {
        Some(a) => PromptProfile::Agent(AgentPrompt {
            name: a.name.clone(),
            description: a.description.clone(),
            instructions: a.system_prompt.clone(),
        }),
        None => PromptProfile::Default,
    };
    // How this message's text files go out, stored with it for the same reason. It is the
    // last one: the placeholder isn't part of the history.
    let mut formed = None;
    if let Some(message) = history
        .last_mut()
        .filter(|_| stored.last().is_some_and(|m| m.id == user_id))
    {
        let room = context::room_for_files(
            message,
            context_window,
            &contents,
            caps.images,
            &tool_ctx,
            &profile,
            &env,
        );
        let window = context_window.unwrap_or(context::DEFAULT_CONTEXT_TOKENS);
        let paths = can_read_files.then(|| tool_ctx.input_paths.clone());
        let mut blocks = std::mem::take(&mut message.blocks);
        // Off the runtime: describing a table reads all of it.
        let (blocks, all) = blocking(move || {
            let changed = set_forms(&mut blocks, &contents, paths.as_deref(), window, room);
            Ok(((blocks, changed), contents))
        })
        .await
        .map_err(fail)?;
        contents = all;
        let (blocks, changed) = blocks;
        message.blocks = blocks;
        if changed {
            user_message.blocks.clone_from(&message.blocks);
            formed = Some(message.blocks.clone());
        }
    }
    services
        .db
        .call(move |c| repo::set_run_state(c, &user_id, &sent, formed.as_deref()))
        .await
        .map_err(fail)?;

    let compiled = context::compile(
        &model,
        &history,
        context_window,
        caps.max_output_tokens,
        &contents,
        caps.images,
        &tool_ctx,
        &profile,
        &env,
    );
    if let Some(fb) = fallback
        .as_mut()
        .filter(|_| run_tools.is_some() && !fallback_takes_tools)
    {
        fb.without_tools = Some(WithoutTools {
            system: context::system_for(
                &profile,
                &SystemParts {
                    environment: &env.prompt,
                    run_state: true,
                    ..SystemParts::default()
                },
            ),
            message: compiled.message_without_tools(),
        });
    }
    if compiled.trimmed_messages > 0 {
        notices.push(format!(
            "Older messages were left out to fit the model's context window ({} omitted).",
            compiled.trimmed_messages
        ));
    }

    let max_tool_steps = resolve_tool_steps(
        global_tool_steps,
        agent.as_ref().and_then(|a| a.max_tool_steps),
        unattended,
    );
    let started = RunStarted {
        run_id,
        chat,
        user_message,
        assistant_message,
    };
    on_prepared(&started);
    let sink = RunRecorder::new(sink, services.db.clone(), assistant_id);
    let result = services.coordinator.start_with_id(
        run_id,
        RunRequest {
            chat_id,
            provider,
            completion: compiled.request,
            tools: run_tools,
            notices,
            fallback,
            max_tool_steps,
            time_limit,
            asks: ask_inbox,
        },
        sink,
    );
    if let Err(e) = result {
        fail_placeholder(&services.db, &started.assistant_message.id, &e);
        return Err(e);
    }
    Ok(started)
}

/// Decides how each text attachment in a new message's `blocks` is sent, and records it there.
/// `paths` are where the model can read the files with its tools; `None` when it can't. False
/// when they all go whole.
fn set_forms(
    blocks: &mut [ContentBlock],
    contents: &AttachmentContents,
    paths: Option<&InputPaths>,
    window: u32,
    room: u64,
) -> bool {
    let mut files = Vec::new();
    let mut texts = Vec::new();
    for block in blocks.iter_mut() {
        let ContentBlock::Attachment {
            id,
            name,
            sent,
            send_in_full,
            ..
        } = block
        else {
            continue;
        };
        let Some(AttachmentContent::Text(text)) = contents.get(id) else {
            continue;
        };
        let path = paths.and_then(|p| p.get(id));
        files.push(File {
            chars: text.chars().count(),
            data: attachment_forms::is_data(name),
            readable: path.is_some(),
            in_full: *send_in_full,
        });
        texts.push((name, sent, text, path));
    }
    let mut changed = false;
    let forms = attachment_forms::choose(&files, window, room);
    for ((name, sent, text, path), form) in texts.into_iter().zip(forms) {
        *sent = match (form, path) {
            (Form::Preview(chars), Some(path)) => Some(SentForm::Preview {
                path: path.clone(),
                lines: u32::try_from(text.lines().count()).unwrap_or(u32::MAX),
                text: attachment_forms::preview_text(name, text, chars),
            }),
            (Form::Start(chars) | Form::Preview(chars), _) => Some(SentForm::Start {
                chars: u32::try_from(chars).unwrap_or(u32::MAX),
            }),
            (Form::Whole, _) => None,
        };
        changed |= sent.is_some();
    }
    changed
}

/// Stores a placeholder whose run never started as failed.
fn fail_placeholder(db: &Db, message_id: &str, e: &Error) {
    let (id, msg) = (message_id.to_owned(), e.to_string());
    db.spawn_job(move |c| close_placeholder(c, &id, &msg));
}

fn close_placeholder(conn: &rusqlite::Connection, message_id: &str, error: &str) -> Result<()> {
    repo::finalize_assistant_message(
        conn,
        message_id,
        &[],
        crate::storage::MessageStatus::Failed,
        None,
        None,
        Some(error),
    )
}
