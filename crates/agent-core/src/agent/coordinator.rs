use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::domain::{
    ApprovalDecision, ChatId, ContentBlock, Message, Role, RunEvent, RunEventPayload, RunId,
    RunPhase, StopReason, ToolCallInfo, ToolCallStatus, ToolPolicy,
};
use crate::providers::common::{arguments_too_large, MAX_TOOL_ARG_BYTES};
use crate::providers::{opaque_within_limit, CompletionRequest, ModelProvider, ProviderEvent};
use crate::{Error, Result};

use super::asks::{Ask, AskInbox, Question};
use super::context::{render_turn, AttachmentContents};
use super::tools::{
    cap_result_with, search, CallPolicy, RunTools, ToolFuture, ToolOutput, FIND_TOOLS,
    LOADED_TOOLS_PART,
};
use super::{EmitterConfig, RunEmitter, ToolHost};

/// Maximum tool calls executed from a single model turn; extra calls get an error result.
const MAX_CALLS_PER_STEP: usize = 16;
/// How much of arguments over `MAX_TOOL_ARG_BYTES` is kept: enough to recognize the call. The
/// rest is useless (it's cut off mid-JSON) and would be stored and replayed on every step.
const OVERSIZED_ARGS_KEPT_CHARS: usize = 1_000;
/// How long a tool call may wait for the user's approval before it is auto-denied. Bounds
/// the run slot a stalled prompt holds (e.g. when the webview is closed mid-approval).
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// While waiting for approval, re-check that the UI is still listening this often.
const APPROVAL_LIVENESS_CHECK: Duration = Duration::from_secs(15);
/// Result returned to the model for calls to a user-disabled tool.
const DISABLED_TOOL_MSG: &str = "This tool is disabled by the user and cannot be called. \
    Tell the user it is disabled (they can re-enable it in the Tools menu) instead of \
    working around it with other tools.";

/// Destination for run events. The host implements this over its IPC channel.
/// Returns `false` when the receiver is gone so the run can stop emitting.
pub trait RunSink: Send + 'static {
    fn send(&self, event: RunEvent) -> bool;

    /// Persist-only content that must not reach the UI (provider continuation state). Called
    /// in stream order relative to `send`. Default: dropped (sinks without storage).
    fn record(&self, _block: &ContentBlock) {}

    /// Persist-only: a finished step whose tool calls are about to run, with everything it
    /// streamed (already sent or recorded) and its calls in the order the model gave them.
    /// The calls' own events come one at a time as they run, each after the previous
    /// call's result, which would store one step as several. Default: dropped.
    fn record_step(&self, _blocks: &[ContentBlock]) {}
}

impl RunSink for mpsc::UnboundedSender<RunEvent> {
    fn send(&self, event: RunEvent) -> bool {
        mpsc::UnboundedSender::send(self, event).is_ok()
    }
}

pub struct RunRequest {
    pub chat_id: ChatId,
    pub provider: Arc<dyn ModelProvider>,
    pub completion: CompletionRequest,
    /// Tools offered this run; `None` disables tool calling entirely.
    pub tools: Option<RunTools>,
    /// Surfaced to the user before generation starts (e.g. "older messages were trimmed").
    pub notices: Vec<String>,
    /// Model to switch to when `provider` fails before producing any output in a step.
    pub fallback: Option<FallbackModel>,
    /// Tool steps (model turns whose tool calls are run) allowed in this run. Once they are
    /// used up the run completes with `StopReason::StepLimit` instead of asking the model
    /// again. The host resolves it (`settings::resolve_tool_steps`); at least 1.
    pub max_tool_steps: usize,
    /// Total time the run may take from when it gets a run slot, waiting for approvals
    /// included. It is then cancelled and completes with `StopReason::TimeLimit`. `None` for
    /// runs someone is watching.
    pub time_limit: Option<Duration>,
    /// Where the questions running tool calls put to the user arrive (`RunAsks`); `None` for
    /// runs nobody watches.
    pub asks: Option<AskInbox>,
}

/// A second model a run may switch to once (user-configured agents).
pub struct FallbackModel {
    pub provider: Arc<dyn ModelProvider>,
    pub provider_id: String,
    pub model: String,
    /// Set when the run offers tools but this model takes none (its server would reject
    /// them): switching then drops the run's tools for good and changes the request to match.
    pub without_tools: Option<WithoutTools>,
}

/// What a request says in place of its tools.
pub struct WithoutTools {
    /// The run's system prompt without its tools section.
    pub system: String,
    /// The current user message saying that there are no tools now, and its place in the
    /// request's messages (`CompiledContext::message_without_tools`).
    pub message: Option<(usize, Message)>,
}

struct PendingApproval {
    tx: oneshot::Sender<ApprovalDecision>,
    /// Needed to persist an `AlwaysAllow` decision as a policy change.
    host: Arc<dyn ToolHost>,
    /// The `(server id, tool)` policies it changes (`CallPolicy::asking`).
    asking: Vec<(String, String)>,
}

type Approvals = Arc<Mutex<HashMap<String, PendingApproval>>>;

/// The ids of the questions announced to the user and not yet closed, and where their
/// answers go: to the run's loop, which passes them to the asker.
#[derive(Clone)]
struct OpenAsks {
    ids: Arc<Mutex<HashSet<String>>>,
    answers: mpsc::UnboundedSender<(String, ApprovalDecision)>,
}

struct ActiveRun {
    run_id: RunId,
    cancel: CancellationToken,
    /// Tool calls paused on user approval, keyed by tool call id.
    approvals: Approvals,
    asks: OpenAsks,
}

/// Owns all in-flight runs. Guarantees at most one active run per chat and bounds the total
/// number of concurrent runs. No lock is held across awaits.
pub struct RunCoordinator {
    active: Mutex<HashMap<ChatId, ActiveRun>>,
    slots: Arc<Semaphore>,
    emitter_config: EmitterConfig,
    /// Runs are spawned on this runtime explicitly so `start` may be called from any thread
    /// (e.g. a host UI thread with no ambient Tokio context).
    runtime: Handle,
}

impl RunCoordinator {
    pub fn new(max_concurrent_runs: usize, runtime: Handle) -> Arc<Self> {
        Arc::new(Self {
            active: Mutex::new(HashMap::new()),
            slots: Arc::new(Semaphore::new(max_concurrent_runs.max(1))),
            emitter_config: EmitterConfig::default(),
            runtime,
        })
    }

    pub fn start<S: RunSink>(self: &Arc<Self>, request: RunRequest, sink: S) -> Result<RunId> {
        let run_id = RunId::new();
        self.start_with_id(run_id, request, sink)?;
        Ok(run_id)
    }

    /// Like `start`, but with a caller-chosen run id (so the host can persist it before the
    /// first event is emitted).
    pub fn start_with_id<S: RunSink>(
        self: &Arc<Self>,
        run_id: RunId,
        request: RunRequest,
        sink: S,
    ) -> Result<()> {
        let cancel = CancellationToken::new();
        let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
        let (answers, answers_rx) = mpsc::unbounded_channel();
        let open = OpenAsks {
            ids: Arc::default(),
            answers,
        };
        {
            let mut active = self.active.lock().expect("coordinator lock poisoned");
            if active.contains_key(&request.chat_id) {
                return Err(Error::RunBusy);
            }
            active.insert(
                request.chat_id,
                ActiveRun {
                    run_id,
                    cancel: cancel.clone(),
                    approvals: approvals.clone(),
                    asks: open.clone(),
                },
            );
        }

        let this = Arc::clone(self);
        let emitter = RunEmitter::new(sink, request.chat_id, run_id, self.emitter_config);
        self.runtime.spawn(async move {
            let chat_id = request.chat_id;
            let asking = Asking {
                inbox: None,
                ids: open.ids,
                answers: answers_rx,
            };
            run_loop(
                request,
                emitter,
                cancel,
                Arc::clone(&this.slots),
                approvals,
                asking,
            )
            .await;
            this.active
                .lock()
                .expect("coordinator lock poisoned")
                .remove(&chat_id);
        });
        Ok(())
    }

    /// Requests cancellation. Returns `false` if the run is unknown or already finished.
    pub fn cancel(&self, run_id: RunId) -> bool {
        let active = self.active.lock().expect("coordinator lock poisoned");
        match active.values().find(|r| r.run_id == run_id) {
            Some(run) => {
                run.cancel.cancel();
                true
            }
            None => false,
        }
    }

    /// Resolves a tool call waiting on user approval. Returns `false` when no matching
    /// approval is pending (unknown id, already answered, or run finished). An
    /// `AlwaysAllow` decision also writes the policy that asked before the call proceeds.
    pub fn resolve_approval(
        &self,
        run_id: RunId,
        call_id: &str,
        decision: ApprovalDecision,
    ) -> bool {
        let approval = {
            let active = self.active.lock().expect("coordinator lock poisoned");
            active
                .values()
                .find(|r| r.run_id == run_id)
                .and_then(|r| r.approvals.lock().expect("approvals lock").remove(call_id))
        };
        match approval {
            Some(a) => {
                if decision == ApprovalDecision::AlwaysAllow {
                    for (server_id, tool) in &a.asking {
                        a.host.set_policy(server_id, tool, ToolPolicy::AlwaysAllow);
                    }
                }
                a.tx.send(decision).is_ok()
            }
            None => false,
        }
    }

    /// Answers a question a running tool call asked (`NetworkAsk`). Returns `false` when it
    /// isn't open (unknown id, already answered or closed, or the run finished).
    pub fn resolve_ask(&self, run_id: RunId, ask_id: &str, decision: ApprovalDecision) -> bool {
        let active = self.active.lock().expect("coordinator lock poisoned");
        let Some(run) = active.values().find(|r| r.run_id == run_id) else {
            return false;
        };
        run.asks.ids.lock().expect("asks lock").remove(ask_id)
            && run.asks.answers.send((ask_id.to_owned(), decision)).is_ok()
    }

    pub fn active_run(&self, chat_id: ChatId) -> Option<RunId> {
        self.active
            .lock()
            .expect("coordinator lock poisoned")
            .get(&chat_id)
            .map(|r| r.run_id)
    }

    pub fn active_count(&self) -> usize {
        self.active.lock().expect("coordinator lock poisoned").len()
    }
}

/// One generation step of the agent loop.
struct Step {
    /// Text, reasoning, provider-opaque state and tool calls in stream order: what is stored
    /// and, rendered, replayed on the next step. Order matters to providers that bind
    /// continuation state (thought signatures, reasoning items) to the content around it.
    blocks: Vec<ContentBlock>,
    calls: Vec<ToolCallInfo>,
    /// Ids of calls whose arguments went over the size limit; they are never run.
    oversized: HashSet<String>,
    stop_reason: StopReason,
}

impl Step {
    /// A step cut off by a token limit never runs its tool calls: the last one's arguments
    /// may be truncated JSON (some adapters already drop it, others can't tell). With no
    /// calls left the run completes here; a call is stored only through the `ToolCall` event
    /// sent when it runs, so none reaches the history. The reply ends as `TruncatedToolCall`
    /// so the user learns what was lost.
    fn drop_cut_off_calls(&mut self) {
        if !self.stop_reason.is_cut_off() || self.calls.is_empty() {
            return;
        }
        self.calls.clear();
        self.stop_reason = StopReason::TruncatedToolCall;
    }

    fn push_text(&mut self, t: &str) {
        match self.blocks.last_mut() {
            Some(ContentBlock::Text { text }) => text.push_str(t),
            _ => self.blocks.push(ContentBlock::Text { text: t.to_owned() }),
        }
    }

    fn push_thinking(&mut self, t: &str) {
        match self.blocks.last_mut() {
            Some(ContentBlock::Thinking { text }) => text.push_str(t),
            _ => self
                .blocks
                .push(ContentBlock::Thinking { text: t.to_owned() }),
        }
    }
}

/// How a generation step ended.
enum StepEnd {
    /// The model finished the turn — possibly with tool calls.
    Done(Step),
    /// Cancelled; `run_loop` reports it.
    Cancelled,
    /// The provider failed. `produced` is whether any output (text, reasoning, tool calls)
    /// reached the UI first — only a failure before output can be retried on a fallback.
    Failed { message: String, produced: bool },
}

/// Streams a single completion. `tools` only names the calls being written.
async fn stream_step<S: RunSink>(
    provider: &Arc<dyn ModelProvider>,
    completion: &CompletionRequest,
    tools: Option<&RunTools>,
    emitter: &mut RunEmitter<S>,
    cancel: &CancellationToken,
) -> StepEnd {
    let mut rx = match provider.stream(completion, cancel.clone()) {
        Ok(rx) => rx,
        Err(e) => {
            return StepEnd::Failed {
                message: e.to_string(),
                produced: false,
            }
        }
    };
    emitter.emit(RunEventPayload::Phase {
        phase: RunPhase::Generating,
    });

    let mut step = Step {
        blocks: Vec::new(),
        calls: Vec::new(),
        oversized: HashSet::new(),
        stop_reason: StopReason::EndTurn,
    };
    let mut produced = false;
    let mut saw_thinking = false;
    loop {
        let flush_at = emitter.flush_deadline();
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return StepEnd::Cancelled,
            _ = async { match flush_at { Some(t) => tokio::time::sleep_until(t).await, None => std::future::pending().await } } => {
                emitter.flush();
            }
            ev = rx.recv() => match ev {
                Some(ProviderEvent::TextDelta(t)) => {
                    produced = true;
                    step.push_text(&t);
                    emitter.push_text(&t);
                }
                // Not user-visible, so it does not count as output for fallback purposes.
                Some(ProviderEvent::Opaque { provider, data }) => {
                    if opaque_within_limit(&data) {
                        let block = ContentBlock::ProviderOpaque { provider: provider.to_owned(), data };
                        emitter.record(&block);
                        step.blocks.push(block);
                    } else {
                        // Never log the payload itself: it is model state, not diagnostics.
                        tracing::warn!(provider, "dropped oversized provider state block");
                    }
                }
                Some(ProviderEvent::ReasoningDelta(text)) => {
                    // Some servers stream an empty thinking channel as whitespace-only
                    // deltas; surfacing those would leave a blank Thinking block.
                    if saw_thinking || !text.trim().is_empty() {
                        saw_thinking = true;
                        produced = true;
                        step.push_thinking(&text);
                        emitter.push_thinking(&text);
                    }
                }
                Some(ProviderEvent::Usage(usage)) => emitter.emit(RunEventPayload::Usage { usage }),
                // Only a passing status, so a failure from here on can still go to the
                // fallback: nothing it would repeat has been shown.
                Some(ProviderEvent::ToolCallStarted { name }) => {
                    let entry = tools.and_then(|t| t.entry(&name));
                    emitter.emit(RunEventPayload::ToolCallStarted {
                        server: entry.map(|e| e.server_name.clone()),
                        tool: entry.map_or_else(|| name.clone(), |e| e.tool.clone()),
                        name,
                    });
                }
                Some(ProviderEvent::ToolCall { id, name, arguments }) => {
                    produced = true;
                    let arguments = if arguments_too_large(&arguments) {
                        step.oversized.insert(id.clone());
                        let kept: String =
                            arguments.chars().take(OVERSIZED_ARGS_KEPT_CHARS).collect();
                        Value::String(format!("{kept}… [too large, cut off]"))
                    } else {
                        serde_json::from_str::<Value>(&arguments)
                            .unwrap_or(Value::String(arguments))
                    };
                    step.blocks.push(ContentBlock::ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                        server: None,
                        tool: Some(name.clone()),
                    });
                    step.calls.push(ToolCallInfo {
                        id,
                        name: name.clone(),
                        server: None,
                        tool: name,
                        arguments,
                    });
                }
                Some(ProviderEvent::Done(stop_reason)) => {
                    step.stop_reason = stop_reason;
                    step.drop_cut_off_calls();
                    return StepEnd::Done(step);
                }
                Some(ProviderEvent::Error(message)) => return StepEnd::Failed { message, produced },
                None => {
                    return StepEnd::Failed { message: "provider stream ended unexpectedly".into(), produced };
                }
            },
        }
        if emitter.is_disconnected() {
            cancel.cancel();
        }
    }
}

/// How one tool call ends. Every variant emits `ToolResult`; `Abort` additionally ends the run.
enum CallEnd {
    Emit {
        content: Value,
        is_error: bool,
        status: ToolCallStatus,
    },
    /// The host refused the call before approval (`ToolHost::refusal`); an error result.
    Refused {
        content: Value,
    },
    Abort,
}

/// The run's questions: where tool calls' questions arrive, which are open, and where the
/// user's answers come in.
struct Asking {
    inbox: Option<AskInbox>,
    ids: Arc<Mutex<HashSet<String>>>,
    answers: mpsc::UnboundedReceiver<(String, ApprovalDecision)>,
}

impl Asking {
    #[cfg(test)]
    fn none() -> Self {
        Self {
            inbox: None,
            ids: Arc::default(),
            answers: mpsc::unbounded_channel().1,
        }
    }

    /// Drives `call` to its end, announcing each question it asks (tagged with `call_id`)
    /// and passing the answers back. A question closes when answered, after
    /// `APPROVAL_TIMEOUT`, or when the call ends. `None` when the run is cancelled or its
    /// listener went away while a question was open.
    async fn serve<S: RunSink>(
        &mut self,
        mut call: ToolFuture,
        call_id: &str,
        emitter: &mut RunEmitter<S>,
        cancel: &CancellationToken,
    ) -> Option<ToolOutput> {
        let Self {
            inbox,
            ids,
            answers,
        } = self;
        let mut waiting: HashMap<
            String,
            (oneshot::Sender<ApprovalDecision>, tokio::time::Instant),
        > = HashMap::new();
        let close = |emitter: &mut RunEmitter<S>, id: String, decision| {
            ids.lock().expect("asks lock").remove(&id);
            emitter.emit(RunEventPayload::AskClosed {
                call_id: call_id.to_owned(),
                id,
                decision,
            });
        };
        let out = loop {
            let deadline = waiting.values().map(|(_, at)| *at).min();
            let was_waiting = !waiting.is_empty();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break None,
                out = &mut call => break Some(out),
                ask = next_ask(inbox) => {
                    let Ask { question, reply } = ask;
                    // The asker already gave up (its command ended).
                    if reply.is_closed() {
                        continue;
                    }
                    let id = uuid::Uuid::new_v4().to_string();
                    ids.lock().expect("asks lock").insert(id.clone());
                    waiting.insert(id.clone(), (reply, tokio::time::Instant::now() + APPROVAL_TIMEOUT));
                    if !was_waiting {
                        emitter.emit(RunEventPayload::Phase { phase: RunPhase::AwaitingApproval });
                    }
                    let Question::Network { host, port } = question;
                    emitter.emit(RunEventPayload::NetworkAsk {
                        call_id: call_id.to_owned(),
                        id,
                        host,
                        port,
                    });
                }
                Some((id, decision)) = answers.recv() => {
                    if let Some((reply, _)) = waiting.remove(&id) {
                        let _ = reply.send(decision);
                        close(emitter, id, Some(decision));
                    }
                }
                _ = async { match deadline { Some(t) => tokio::time::sleep_until(t).await, None => std::future::pending().await } } => {
                    let now = tokio::time::Instant::now();
                    let expired: Vec<String> = waiting
                        .iter()
                        .filter(|(_, (_, at))| *at <= now)
                        .map(|(id, _)| id.clone())
                        .collect();
                    for id in expired {
                        waiting.remove(&id);
                        close(emitter, id, None);
                    }
                }
                _ = tokio::time::sleep(APPROVAL_LIVENESS_CHECK), if was_waiting => {
                    if emitter.is_disconnected() {
                        cancel.cancel();
                        break None;
                    }
                }
            }
            if was_waiting && waiting.is_empty() {
                emitter.emit(RunEventPayload::Phase {
                    phase: RunPhase::CallingTools,
                });
            }
        };
        // Still open: the call ended (or the run stopped) before an answer.
        for (id, _) in waiting.drain() {
            close(emitter, id, None);
        }
        out
    }
}

/// The next question in `inbox`; never, once nothing can ask any more.
async fn next_ask(inbox: &mut Option<AskInbox>) -> Ask {
    loop {
        match inbox {
            Some(i) => match i.0.recv().await {
                Some(ask) => return ask,
                None => *inbox = None,
            },
            None => std::future::pending().await,
        }
    }
}

/// Waits for a run slot, then drives the run to its end within its time limit.
async fn run_loop<S: RunSink>(
    request: RunRequest,
    mut emitter: RunEmitter<S>,
    cancel: CancellationToken,
    slots: Arc<Semaphore>,
    approvals: Approvals,
    asking: Asking,
) {
    emitter.emit(RunEventPayload::Phase {
        phase: RunPhase::Queued,
    });
    let _permit = tokio::select! {
        _ = cancel.cancelled() => {
            emitter.emit(RunEventPayload::Cancelled);
            return;
        }
        permit = slots.acquire_owned() => match permit {
            Ok(p) => p,
            Err(_) => {
                emitter.emit(RunEventPayload::Failed { message: "run scheduler is shut down".into() });
                return;
            }
        },
    };

    let time_limit = request.time_limit;
    let (end, timed_out) = {
        let steps = run_steps(request, &mut emitter, &cancel, &approvals, asking);
        tokio::pin!(steps);
        tokio::select! {
            biased;
            end = &mut steps => (end, false),
            _ = async { match time_limit { Some(t) => tokio::time::sleep(t).await, None => std::future::pending().await } } => {
                // The user may have stopped it just before.
                let timed_out = !cancel.is_cancelled();
                cancel.cancel();
                (steps.await, timed_out)
            }
        }
    };
    match end {
        RunEnd::Finished => {}
        RunEnd::Cancelled if timed_out => {
            emitter.emit(RunEventPayload::Phase {
                phase: RunPhase::Completed,
            });
            emitter.emit(RunEventPayload::Completed {
                stop_reason: StopReason::TimeLimit,
            });
        }
        RunEnd::Cancelled => emitter.emit(RunEventPayload::Cancelled),
    }
}

/// How `run_steps` ended.
enum RunEnd {
    /// Completed or failed; the terminal payload has been emitted.
    Finished,
    /// Cancelled; the caller emits the terminal payload, since it knows why.
    Cancelled,
}

/// The agent loop: asks the model, runs the tools it calls, and repeats.
async fn run_steps<S: RunSink>(
    mut request: RunRequest,
    emitter: &mut RunEmitter<S>,
    cancel: &CancellationToken,
    approvals: &Approvals,
    mut asking: Asking,
) -> RunEnd {
    asking.inbox = request.asks.take();
    emitter.emit(RunEventPayload::Phase {
        phase: RunPhase::Preparing,
    });
    for message in request.notices {
        emitter.emit(RunEventPayload::Notice { message });
    }

    let mut provider = request.provider;
    let mut fallback = request.fallback;
    let mut tools = request.tools;
    let mut completion = request.completion;
    let mut tool_steps = 0usize;
    let max_tool_steps = request.max_tool_steps.max(1);

    loop {
        // Re-derive the offered definitions each step: on-demand loading adds tools as
        // `find_tools` loads them, and a "always allow" decision can unblock a tool mid-run.
        completion.tools = tools.as_ref().map(|t| t.specs()).unwrap_or_default();

        let step = match stream_step(&provider, &completion, tools.as_ref(), emitter, cancel).await
        {
            StepEnd::Done(step) => step,
            StepEnd::Cancelled => return RunEnd::Cancelled,
            StepEnd::Failed { message, produced } => {
                // Switch once, and only before anything was shown: retrying after partial
                // output would duplicate it. The run then stays on the fallback.
                if let Some(fb) = fallback.take().filter(|_| !produced) {
                    tracing::warn!(model = %completion.model, fallback = %fb.model, error = %message, "model failed; switching to fallback");
                    emitter.emit(RunEventPayload::ModelSwitched {
                        provider_id: fb.provider_id,
                        model: fb.model.clone(),
                        reason: message,
                    });
                    provider = fb.provider;
                    completion.model = fb.model;
                    if let Some(without) = fb.without_tools {
                        tools = None;
                        completion.system = Some(without.system);
                        if let Some((i, message)) = without.message {
                            completion.messages[i] = message;
                        }
                    }
                    continue;
                }
                emitter.emit(RunEventPayload::Phase {
                    phase: RunPhase::Failed,
                });
                emitter.emit(RunEventPayload::Failed { message });
                return RunEnd::Finished;
            }
        };
        if step.calls.is_empty() || tools.is_none() {
            emitter.emit(RunEventPayload::Phase {
                phase: RunPhase::Completed,
            });
            emitter.emit(RunEventPayload::Completed {
                stop_reason: step.stop_reason,
            });
            return RunEnd::Finished;
        }
        tool_steps += 1;

        // Stored before any call runs, in stream order. The results follow it below.
        emitter.record_step(&step.blocks);
        let mut blocks = step.blocks;

        // Execute the calls in order; each emits ToolCall → (statuses) → ToolResult.
        let mut first_execute = true;
        // Calls refused in this step, by name and arguments. A host may let a refused call
        // through when the model sends it again after reading why (`ToolHost::refusal`);
        // an identical call later in the same response was sent before that, so it gets the
        // same refusal without reaching the host.
        let mut refused: Vec<(String, Value, Value)> = Vec::new();
        for (idx, mut call) in step.calls.into_iter().enumerate() {
            // Fill display routing (server name, original tool name) from the catalog.
            if let Some(e) = tools.as_ref().and_then(|t| t.entry(&call.name)) {
                call.server = Some(e.server_name.clone());
                call.tool = e.tool.clone();
            }
            emitter.emit(RunEventPayload::ToolCall { call: call.clone() });
            if idx >= MAX_CALLS_PER_STEP {
                let content = serde_json::json!([{ "type": "text", "text": format!(
                    "Too many tool calls in one step (max {MAX_CALLS_PER_STEP}); this call was not executed."
                )}]);
                blocks.push(ContentBlock::ToolResult {
                    call_id: call.id.clone(),
                    content: content.clone(),
                    is_error: true,
                    status: Some(ToolCallStatus::Failed),
                });
                emitter.emit(RunEventPayload::ToolResult {
                    call_id: call.id,
                    content,
                    is_error: true,
                    status: ToolCallStatus::Failed,
                });
                continue;
            }
            let earlier = refused
                .iter()
                .find(|(name, arguments, _)| *name == call.name && *arguments == call.arguments)
                .map(|(_, _, content)| content.clone());
            let end = match earlier {
                _ if step.oversized.contains(&call.id) => CallEnd::Emit {
                    content: serde_json::json!([{ "type": "text", "text": format!(
                        "Tool `{}` was not run: its arguments are too large (over {} MB). \
                         Send less in one call.",
                        call.name,
                        MAX_TOOL_ARG_BYTES / (1024 * 1024)
                    )}]),
                    is_error: true,
                    status: ToolCallStatus::Failed,
                },
                Some(content) => CallEnd::Refused { content },
                None => {
                    execute_call(
                        &call,
                        &mut tools,
                        approvals,
                        &mut asking,
                        emitter,
                        cancel,
                        &mut first_execute,
                    )
                    .await
                }
            };
            let (content, is_error, status) = match end {
                CallEnd::Abort => {
                    emitter.emit(RunEventPayload::ToolResult {
                        call_id: call.id,
                        content: Value::Array(Vec::new()),
                        is_error: true,
                        status: ToolCallStatus::Cancelled,
                    });
                    return RunEnd::Cancelled;
                }
                CallEnd::Refused { content } => {
                    refused.push((call.name.clone(), call.arguments.clone(), content.clone()));
                    (content, true, ToolCallStatus::Failed)
                }
                CallEnd::Emit {
                    content,
                    is_error,
                    status,
                } => (content, is_error, status),
            };
            blocks.push(ContentBlock::ToolResult {
                call_id: call.id.clone(),
                content: content.clone(),
                is_error,
                status: Some(status),
            });
            emitter.emit(RunEventPayload::ToolResult {
                call_id: call.id,
                content,
                is_error,
                status,
            });
            if emitter.is_disconnected() {
                cancel.cancel();
            }
        }
        if let Some(tools) = &mut tools {
            tools.finish_step(&blocks);
        }
        // Through the renderer that later turns use on the stored reply, so they repeat what
        // the next step is about to send (#155).
        completion.messages.extend(render_turn(
            &Message {
                role: Role::Assistant,
                blocks,
            },
            &AttachmentContents::new(),
            false,
        ));
        // Budget used up: stop before asking the model again, so no tool call it requests
        // is dropped and the stored reply ends on complete tool results — a new user turn
        // ("Continue") then replays cleanly on every provider.
        if tool_steps >= max_tool_steps {
            emitter.emit(RunEventPayload::Phase {
                phase: RunPhase::Completed,
            });
            emitter.emit(RunEventPayload::Completed {
                stop_reason: StopReason::StepLimit,
            });
            return RunEnd::Finished;
        }
    }
}

/// Executes one model tool call: resolve it against the run's catalog, enforce policy,
/// wait for approval when required, then invoke the host. Emits `ToolStatus` transitions.
async fn execute_call<S: RunSink>(
    call: &ToolCallInfo,
    tools: &mut Option<RunTools>,
    approvals: &Approvals,
    asking: &mut Asking,
    emitter: &mut RunEmitter<S>,
    cancel: &CancellationToken,
    first_execute: &mut bool,
) -> CallEnd {
    macro_rules! emit_now {
        ($status:expr) => {
            emitter.emit(RunEventPayload::ToolStatus {
                call_id: call.id.clone(),
                status: $status,
                approval: None,
            })
        };
    }
    // Arguments must be a JSON object. Anything else (malformed text, a bare scalar) must
    // not reach the tool: it would be called with silently-empty arguments, possibly after
    // the user approved a different-looking call.
    let parsed = match &call.arguments {
        Value::Null => Value::Object(serde_json::Map::new()),
        Value::Object(_) => call.arguments.clone(),
        Value::String(s) if s.trim().is_empty() => Value::Object(serde_json::Map::new()),
        _ => {
            return CallEnd::Emit {
                content: serde_json::json!([{ "type": "text", "text": format!(
                    "Tool `{}` was called with malformed arguments (expected a JSON object).",
                    call.name
                )}]),
                is_error: true,
                status: ToolCallStatus::Failed,
            };
        }
    };

    // The built-in search tool is read-only metadata: it never needs approval.
    if call.name == FIND_TOOLS {
        emit_now!(ToolCallStatus::Running);
        let out = match tools {
            Some(t) if t.is_on_demand() => t.find_tools(&parsed),
            _ => ToolOutput::text(
                "Tool search is not active; all tools are already available.",
                true,
            ),
        };
        return CallEnd::Emit {
            content: cap_result_with(
                out.content,
                tools.as_ref().map(|t| t.result_cap).unwrap_or(usize::MAX),
            ),
            is_error: out.is_error,
            status: if out.is_error {
                ToolCallStatus::Failed
            } else {
                ToolCallStatus::Completed
            },
        };
    }

    let Some(run_tools) = tools.as_mut() else {
        return CallEnd::Emit {
            content: Value::Array(Vec::new()),
            is_error: true,
            status: ToolCallStatus::Failed,
        };
    };
    if run_tools.entry(&call.name).is_none() {
        // Check disabled first: in on-demand mode a disabled tool must not send the model
        // looking for it with `find_tools` (which can never return it).
        if run_tools.is_disabled(&call.name) {
            return CallEnd::Emit {
                content: serde_json::json!([{ "type": "text", "text": DISABLED_TOOL_MSG }]),
                is_error: true,
                status: ToolCallStatus::Blocked,
            };
        }
        if !run_tools.is_on_demand() {
            return CallEnd::Emit {
                content: serde_json::json!([{ "type": "text", "text": format!("Unknown tool `{}`.", call.name) }]),
                is_error: true,
                status: ToolCallStatus::Failed,
            };
        }
        // The model guessed a real catalog name without searching: load it so the retry
        // carries the actual definition — a find_tools round trip isn't needed.
        if run_tools.load(&call.name) {
            return CallEnd::Emit {
                content: serde_json::json!([
                    { "type": "text", "text": format!(
                        "Tool `{}` was not loaded; it is now loaded and its definition is \
                         available. Call it again with the correct arguments.",
                        call.name
                    )},
                    { "type": LOADED_TOOLS_PART, "names": [call.name.clone()] },
                ]),
                is_error: false,
                status: ToolCallStatus::Completed,
            };
        }
        let suggestions = search(run_tools.catalog(), &call.name, 3)
            .into_iter()
            .map(|i| format!("`{}`", run_tools.catalog()[i].spec.name))
            .collect::<Vec<_>>()
            .join(", ");
        let hint = if suggestions.is_empty() {
            String::new()
        } else {
            format!(" Did you mean: {suggestions}?")
        };
        return CallEnd::Emit {
            content: serde_json::json!([{ "type": "text", "text": format!(
                "Tool `{}` is not loaded. Call `{FIND_TOOLS}` to find and load tools first.{hint}",
                call.name
            )}]),
            is_error: true,
            status: ToolCallStatus::Failed,
        };
    }
    let entry = run_tools.entry(&call.name).expect("checked above");
    let result_cap = run_tools.result_cap;
    let host = run_tools.host.clone();
    let (server_id, tool_name) = (entry.server_id.clone(), entry.tool.clone());
    let permission = host.policy_for_call(&server_id, &tool_name, &parsed);
    let blocked = |p: CallPolicy| CallEnd::Emit {
        content: serde_json::json!([{
            "type": "text",
            "text": p.blocked.as_deref().unwrap_or(DISABLED_TOOL_MSG),
        }]),
        is_error: true,
        status: ToolCallStatus::Blocked,
    };
    if permission.policy != ToolPolicy::Block {
        if let Some(refusal) = host.refusal(&server_id, &tool_name, &parsed) {
            // Capped like any result: a refusal can quote the model's own arguments.
            return CallEnd::Refused {
                content: cap_result_with(
                    serde_json::json!([{ "type": "text", "text": refusal }]),
                    result_cap,
                ),
            };
        }
    }
    match permission.policy {
        ToolPolicy::Block => return blocked(permission),
        ToolPolicy::Ask => {
            // Registered before the prompt is announced, so a host may answer as soon as it
            // sees `PendingApproval` (the CLI denies at once when nobody can answer).
            let (tx, mut rx) = oneshot::channel::<ApprovalDecision>();
            approvals.lock().expect("approvals lock").insert(
                call.id.clone(),
                PendingApproval {
                    tx,
                    host: host.clone(),
                    asking: permission.asking.clone(),
                },
            );
            emitter.emit(RunEventPayload::Phase {
                phase: RunPhase::AwaitingApproval,
            });
            emitter.emit(RunEventPayload::ToolStatus {
                call_id: call.id.clone(),
                status: ToolCallStatus::PendingApproval,
                approval: permission.approval(),
            });
            if emitter.is_disconnected() {
                approvals.lock().expect("approvals lock").remove(&call.id);
                cancel.cancel();
                return CallEnd::Abort;
            }
            enum Waited {
                Decision(ApprovalDecision),
                TimedOut,
                Gone,
            }
            let deadline = tokio::time::Instant::now() + APPROVAL_TIMEOUT;
            let waited = loop {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        approvals.lock().expect("approvals lock").remove(&call.id);
                        return CallEnd::Abort;
                    }
                    d = &mut rx => break match d {
                        Ok(d) => Waited::Decision(d),
                        Err(_) => Waited::Gone,
                    },
                    _ = tokio::time::sleep_until(deadline) => break Waited::TimedOut,
                    _ = tokio::time::sleep(APPROVAL_LIVENESS_CHECK) => {
                        if emitter.is_disconnected() {
                            cancel.cancel();
                            approvals.lock().expect("approvals lock").remove(&call.id);
                            return CallEnd::Abort;
                        }
                    }
                }
            };
            let decision = match waited {
                Waited::Decision(d) => d,
                Waited::TimedOut => {
                    approvals.lock().expect("approvals lock").remove(&call.id);
                    emitter.emit(RunEventPayload::Notice {
                        message: format!(
                            "Tool call `{}` was denied: approval timed out.",
                            call.name
                        ),
                    });
                    return CallEnd::Emit {
                        content: serde_json::json!([{ "type": "text", "text": "The user did not respond to the approval prompt in time; this call was denied." }]),
                        is_error: true,
                        status: ToolCallStatus::Denied,
                    };
                }
                // The approval entry vanished without an answer (run torn down).
                Waited::Gone => return CallEnd::Abort,
            };
            match decision {
                ApprovalDecision::Deny => {
                    return CallEnd::Emit {
                        content: serde_json::json!([{ "type": "text", "text": "The user denied this tool call." }]),
                        is_error: true,
                        status: ToolCallStatus::Denied,
                    };
                }
                ApprovalDecision::AllowOnce | ApprovalDecision::AlwaysAllow => {}
            }
        }
        ToolPolicy::AlwaysAllow => {}
    }

    // Permission state is live, and an approval can sit open while the user turns a tool
    // off. An allow-once answer authorizes the call only if it is still permitted now.
    let now = host.policy_for_call(&server_id, &tool_name, &parsed);
    if now.policy == ToolPolicy::Block {
        return blocked(now);
    }

    if *first_execute {
        *first_execute = false;
        emitter.emit(RunEventPayload::Phase {
            phase: RunPhase::CallingTools,
        });
    }
    emit_now!(ToolCallStatus::Running);
    let running = host.call(&server_id, &tool_name, parsed, cancel.clone());
    let Some(out) = asking.serve(running, &call.id, emitter, cancel).await else {
        return CallEnd::Abort;
    };
    CallEnd::Emit {
        content: cap_result_with(out.content, result_cap),
        is_error: out.is_error,
        status: if out.is_error {
            ToolCallStatus::Failed
        } else {
            ToolCallStatus::Completed
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::agent::ToolFuture;
    use crate::domain::Message;
    use crate::providers::fake::FakeProvider;

    fn request(chat_id: ChatId, delay: Duration) -> RunRequest {
        RunRequest {
            chat_id,
            provider: Arc::new(FakeProvider {
                chunk_delay: delay,
                chunk_chars: 2,
            }),
            completion: CompletionRequest {
                model: "fake".into(),
                system: None,
                messages: vec![Message::text(Role::User, "ping")],
                max_output_tokens: None,
                tools: Vec::new(),
            },
            tools: None,
            notices: Vec::new(),
            fallback: None,
            max_tool_steps: 25,
            time_limit: None,
            asks: None,
        }
    }

    /// Fails every request, before any output when `after` is empty.
    struct FailingProvider {
        after: &'static str,
    }

    impl ModelProvider for FailingProvider {
        fn id(&self) -> &str {
            "failing"
        }
        fn capabilities(&self) -> crate::providers::Capabilities {
            Default::default()
        }
        fn stream(
            &self,
            _request: &CompletionRequest,
            _cancel: CancellationToken,
        ) -> Result<mpsc::Receiver<ProviderEvent>> {
            let (tx, rx) = mpsc::channel(8);
            let after = self.after;
            tokio::spawn(async move {
                if !after.is_empty() {
                    let _ = tx.send(ProviderEvent::TextDelta(after.into())).await;
                }
                let _ = tx
                    .send(ProviderEvent::Error("model is offline".into()))
                    .await;
            });
            Ok(rx)
        }
    }

    fn fallback() -> Option<FallbackModel> {
        Some(FallbackModel {
            provider: Arc::new(FakeProvider {
                chunk_delay: Duration::ZERO,
                chunk_chars: 8,
            }),
            provider_id: "sim".into(),
            model: "backup".into(),
            without_tools: None,
        })
    }

    #[tokio::test]
    async fn switches_to_fallback_when_primary_fails_before_output() {
        let coord = RunCoordinator::new(1, Handle::current());
        let (tx, rx) = mpsc::unbounded_channel();
        let mut req = request(ChatId::new(), Duration::ZERO);
        req.provider = Arc::new(FailingProvider { after: "" });
        req.fallback = fallback();
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert!(events.iter().any(|e| matches!(
            &e.payload,
            RunEventPayload::ModelSwitched { model, reason, .. }
                if model == "backup" && reason.contains("offline")
        )));
        let text: String = events
            .iter()
            .filter_map(|e| match &e.payload {
                RunEventPayload::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("`backup` model"), "fallback answered: {text}");
        assert_eq!(
            events.last().unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::EndTurn
            }
        );
    }

    #[tokio::test]
    async fn no_fallback_after_partial_output() {
        let coord = RunCoordinator::new(1, Handle::current());
        let (tx, rx) = mpsc::unbounded_channel();
        let mut req = request(ChatId::new(), Duration::ZERO);
        req.provider = Arc::new(FailingProvider { after: "partial" });
        req.fallback = fallback();
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert!(!events
            .iter()
            .any(|e| matches!(e.payload, RunEventPayload::ModelSwitched { .. })));
        assert!(matches!(
            events.last().unwrap().payload,
            RunEventPayload::Failed { .. }
        ));
    }

    async fn collect(mut rx: mpsc::UnboundedReceiver<RunEvent>) -> Vec<RunEvent> {
        let mut out = Vec::new();
        while let Some(e) = rx.recv().await {
            out.push(e);
        }
        out
    }

    #[tokio::test]
    async fn completes_with_ordered_events_and_frees_slot() {
        let coord = RunCoordinator::new(2, Handle::current());
        let (tx, rx) = mpsc::unbounded_channel();
        let chat = ChatId::new();
        coord.start(request(chat, Duration::ZERO), tx).unwrap();
        let events = collect(rx).await;
        assert!(events.windows(2).all(|w| w[0].seq + 1 == w[1].seq));
        assert_eq!(
            events.first().unwrap().payload,
            RunEventPayload::Phase {
                phase: RunPhase::Queued
            }
        );
        assert_eq!(
            events.last().unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::EndTurn
            }
        );
        let text: String = events
            .iter()
            .filter_map(|e| match &e.payload {
                RunEventPayload::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("> ping"));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(coord.active_count(), 0);
    }

    #[tokio::test]
    async fn rejects_second_run_on_same_chat_and_cancels() {
        let coord = RunCoordinator::new(2, Handle::current());
        let chat = ChatId::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let run_id = coord
            .start(request(chat, Duration::from_millis(20)), tx)
            .unwrap();
        let (tx2, _rx2) = mpsc::unbounded_channel();
        assert!(matches!(
            coord.start(request(chat, Duration::ZERO), tx2),
            Err(Error::RunBusy)
        ));
        assert_eq!(coord.active_run(chat), Some(run_id));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(coord.cancel(run_id));
        let events = collect(rx).await;
        assert_eq!(events.last().unwrap().payload, RunEventPayload::Cancelled);
        assert!(
            !coord.cancel(run_id),
            "cancel after completion should report false"
        );
    }

    #[test]
    fn start_works_from_a_thread_without_runtime_context() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let coord = RunCoordinator::new(1, rt.handle().clone());
        let (tx, mut rx) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            coord
                .start(request(ChatId::new(), Duration::ZERO), tx)
                .unwrap()
        })
        .join()
        .unwrap();
        let last = rt.block_on(async {
            let mut last = None;
            while let Some(e) = rx.recv().await {
                last = Some(e);
            }
            last
        });
        assert_eq!(
            last.unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::EndTurn
            }
        );
    }

    /// Replays one scripted event list per step and captures every request it receives.
    struct ScriptedProvider {
        steps: Mutex<Vec<Vec<ProviderEvent>>>,
        requests: Arc<Mutex<Vec<CompletionRequest>>>,
    }

    impl ModelProvider for ScriptedProvider {
        fn id(&self) -> &str {
            "scripted"
        }
        fn capabilities(&self) -> crate::providers::Capabilities {
            Default::default()
        }
        fn family(&self) -> Option<&'static str> {
            Some("test_family")
        }
        fn stream(
            &self,
            request: &CompletionRequest,
            _cancel: CancellationToken,
        ) -> Result<mpsc::Receiver<ProviderEvent>> {
            self.requests.lock().unwrap().push(request.clone());
            let events = self.steps.lock().unwrap().remove(0);
            let (tx, rx) = mpsc::channel(32);
            tokio::spawn(async move {
                for e in events {
                    let _ = tx.send(e).await;
                }
            });
            Ok(rx)
        }
    }

    /// Forwards UI events to a channel and captures persist-only blocks separately.
    struct RecordingSink {
        tx: mpsc::UnboundedSender<RunEvent>,
        recorded: Arc<Mutex<Vec<ContentBlock>>>,
    }

    impl RunSink for RecordingSink {
        fn send(&self, event: RunEvent) -> bool {
            self.tx.send(event).is_ok()
        }
        fn record(&self, block: &ContentBlock) {
            self.recorded.lock().unwrap().push(block.clone());
        }
    }

    #[tokio::test]
    async fn provider_state_is_replayed_in_order_and_never_reaches_the_ui() {
        use crate::agent::tools::tests as tool_tests;
        let opaque = |sig: &str| ProviderEvent::Opaque {
            provider: "test_family",
            data: serde_json::json!({ "sig": sig }),
        };
        let huge = "x".repeat(crate::providers::MAX_OPAQUE_BYTES + 1);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = ScriptedProvider {
            steps: Mutex::new(vec![
                vec![
                    ProviderEvent::TextDelta("Let me ".into()),
                    ProviderEvent::TextDelta("check.".into()),
                    opaque("sig-1"),
                    ProviderEvent::ToolCall {
                        id: "c1".into(),
                        name: "fs__read".into(),
                        arguments: "{}".into(),
                    },
                    ProviderEvent::Done(StopReason::ToolUse),
                ],
                vec![
                    ProviderEvent::TextDelta("done".into()),
                    opaque(&huge),
                    opaque("sig-2"),
                    ProviderEvent::Done(StopReason::EndTurn),
                ],
            ]),
            requests: requests.clone(),
        };
        let mut namer = crate::agent::tools::ToolNamer::new();
        let catalog = vec![tool_tests::entry("fs", "read", "Read", &mut namer)];
        let mut req = request(ChatId::new(), Duration::ZERO);
        req.provider = Arc::new(provider);
        req.tools = Some(RunTools::new(
            Arc::new(tool_tests::NoopHost),
            catalog,
            false,
            5,
            &[],
            8192,
        ));
        let (tx, rx) = mpsc::unbounded_channel();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let coord = RunCoordinator::new(1, Handle::current());
        coord
            .start(
                req,
                RecordingSink {
                    tx,
                    recorded: recorded.clone(),
                },
            )
            .unwrap();
        let events = collect(rx).await;
        assert!(matches!(
            events.last().unwrap().payload,
            RunEventPayload::Completed { .. }
        ));

        let block = |sig: &str| ContentBlock::ProviderOpaque {
            provider: "test_family".into(),
            data: serde_json::json!({ "sig": sig }),
        };
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let n = requests[1].messages.len();
        let assistant = &requests[1].messages[n - 2];
        assert_eq!(assistant.role, Role::Assistant);
        assert_eq!(
            assistant.blocks,
            vec![
                ContentBlock::Text {
                    text: "Let me check.".into()
                },
                block("sig-1"),
                ContentBlock::ToolCall {
                    id: "c1".into(),
                    name: "fs__read".into(),
                    arguments: serde_json::json!({}),
                    server: None,
                    tool: Some("fs__read".into()),
                },
            ]
        );
        assert_eq!(requests[1].messages[n - 1].role, Role::Tool);
        // The oversized block was dropped; the rest were persisted in order.
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![block("sig-1"), block("sig-2")]
        );
        let wire = serde_json::to_string(&events).unwrap();
        assert!(!wire.contains("sig-") && !wire.contains("test_family"));
    }

    fn tool_step(id: &str) -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::TextDelta(format!("step {id}")),
            ProviderEvent::ToolCall {
                id: id.into(),
                name: "fs__read".into(),
                arguments: "{}".into(),
            },
            ProviderEvent::Done(StopReason::ToolUse),
        ]
    }

    fn scripted_tool_run(
        steps: Vec<Vec<ProviderEvent>>,
        max_tool_steps: usize,
    ) -> (RunRequest, Arc<Mutex<Vec<CompletionRequest>>>) {
        use crate::agent::tools::tests as tool_tests;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut namer = crate::agent::tools::ToolNamer::new();
        let catalog = vec![tool_tests::entry("fs", "read", "Read", &mut namer)];
        let mut req = request(ChatId::new(), Duration::ZERO);
        req.provider = Arc::new(ScriptedProvider {
            steps: Mutex::new(steps),
            requests: requests.clone(),
        });
        req.tools = Some(RunTools::new(
            Arc::new(tool_tests::NoopHost),
            catalog,
            false,
            5,
            &[],
            8192,
        ));
        req.max_tool_steps = max_tool_steps;
        (req, requests)
    }

    /// Tools loaded during a run are offered after those before them, and the next turn, going
    /// by the stored reply, offers the same in the same order (#156).
    #[tokio::test]
    async fn tools_loaded_by_a_run_are_the_ones_the_next_turn_offers() {
        use crate::agent::tools::tests as tool_tests;
        let mut namer = crate::agent::tools::ToolNamer::new();
        let catalog: Vec<_> = ["alpha", "beta", "gamma"]
            .iter()
            .map(|t| tool_tests::entry("fs", t, t, &mut namer))
            .collect();
        let tools = |history: &[Message]| {
            let host = Arc::new(tool_tests::NoopHost);
            RunTools::new(host, catalog.clone(), true, 5, history, 8192)
        };
        let calls = |calls: &[(&str, &str)]| {
            let mut step: Vec<ProviderEvent> = calls
                .iter()
                .enumerate()
                .map(|(i, (name, arguments))| ProviderEvent::ToolCall {
                    id: format!("c{i}"),
                    name: (*name).into(),
                    arguments: (*arguments).into(),
                })
                .collect();
            step.push(ProviderEvent::Done(StopReason::ToolUse));
            step
        };
        let (mut req, requests) = scripted_tool_run(
            vec![
                // Loaded and called in one response.
                calls(&[(FIND_TOOLS, r#"{"query":"gamma"}"#), ("fs__gamma", "{}")]),
                // Called without a search: loaded on the spot.
                calls(&[("fs__alpha", "{}"), ("fs__gamma", "{}")]),
                vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Done(StopReason::EndTurn),
                ],
            ],
            5,
        );
        req.tools = Some(tools(&[]));
        let (tx, rx) = mpsc::unbounded_channel();
        RunCoordinator::new(1, Handle::current())
            .start(req, tx)
            .unwrap();
        collect(rx).await;
        let requests = requests.lock().unwrap();
        let offered = |specs: &[crate::providers::ToolSpec]| -> Vec<String> {
            specs.iter().map(|s| s.name.clone()).collect()
        };
        let sent: Vec<_> = requests.iter().map(|r| offered(&r.tools)).collect();
        assert_eq!(sent[0], [FIND_TOOLS]);
        assert_eq!(sent[1], [FIND_TOOLS, "fs__gamma"]);
        assert_eq!(sent[2], [FIND_TOOLS, "fs__gamma", "fs__alpha"]);
        let restored = tools(&requests[2].messages);
        assert_eq!(offered(&restored.specs()), sent[2]);
    }

    /// The append-only invariant (#155) through the real path: what a run sends, stored by
    /// the recorder and read back, is what the next turn's request starts with.
    #[tokio::test]
    async fn the_next_turn_repeats_a_stored_run_exactly() {
        use crate::agent::append_only_tests::ADAPTERS;
        use crate::agent::context::{compile, PromptProfile, ToolContext};
        use crate::agent::environment::EnvContext;
        use crate::agent::RunRecorder;
        use crate::storage::{chats, Db};

        let text = |t: &str| ProviderEvent::TextDelta(t.into());
        // Some servers number each response's calls from zero.
        let call = |n: u32| ProviderEvent::ToolCall {
            id: format!("call_{n}"),
            name: "fs__read".into(),
            arguments: format!("{{\"path\":\"{n}\",\"all\":true}}"),
        };
        let reasoning = |sig: &str| ProviderEvent::Opaque {
            provider: crate::providers::anthropic::FAMILY,
            data: serde_json::json!({
                "block": { "type": "thinking", "thinking": "", "signature": sig }
            }),
        };
        let step = |sig: &str| {
            vec![
                ProviderEvent::ReasoningDelta("hmm".into()),
                reasoning(sig),
                text("Let me "),
                text("look."),
                call(0),
                text("And"),
                call(1),
                ProviderEvent::Done(StopReason::ToolUse),
            ]
        };
        let last = vec![
            reasoning("sig-3"),
            text("Done."),
            ProviderEvent::Done(StopReason::EndTurn),
        ];
        let (mut req, requests) = scripted_tool_run(vec![step("sig-1"), step("sig-2"), last], 5);
        let compiled = |history: &[Message]| {
            compile(
                "m",
                history,
                Some(100_000),
                None,
                &AttachmentContents::new(),
                false,
                &ToolContext::default(),
                &PromptProfile::Default,
                &EnvContext::default(),
            )
            .request
        };
        let mut history = vec![Message::text(Role::User, "read both")];
        req.completion = compiled(&history);

        let db = Db::in_memory().unwrap();
        let chat = db.call(|c| chats::create_chat(c, "t")).await.unwrap().id;
        let reply = db
            .call(move |c| chats::begin_assistant_message(c, chat, RunId::new(), "p", "m"))
            .await
            .unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        RunCoordinator::new(1, Handle::current())
            .start(req, RunRecorder::new(tx, db.clone(), reply))
            .unwrap();
        collect(rx).await;
        let stored = db.call(move |c| chats::get_chat(c, chat)).await.unwrap();
        history.push(Message {
            role: Role::Assistant,
            blocks: stored.messages[0].blocks.clone(),
        });
        history.push(Message::text(Role::User, "thanks"));

        let mut requests = requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        requests.push(compiled(&history));
        for adapter in &ADAPTERS {
            let sent: Vec<_> = requests.iter().map(|r| adapter.read(r)).collect();
            for (n, pair) in sent.windows(2).enumerate() {
                let same = pair[0].iter().zip(&pair[1]).take_while(|(a, b)| a == b);
                assert_eq!(same.count(), pair[0].len(), "{} after {n}", adapter.name);
                assert!(pair[1].len() > pair[0].len(), "{} after {n}", adapter.name);
            }
            if adapter.name == "anthropic" {
                let all = sent[3].concat();
                assert!(["sig-1", "sig-2", "sig-3"].iter().all(|s| all.contains(s)));
            }
        }
    }

    /// The switch can come after steps that called tools: they stay in the request, and the
    /// message before them says that there are none now.
    #[tokio::test]
    async fn a_fallback_without_tools_after_a_tool_step_is_told_so() {
        let (mut req, sent) = scripted_tool_run(
            vec![
                tool_step("c1"),
                vec![ProviderEvent::Error("model is offline".into())],
            ],
            5,
        );
        let backup = Arc::new(Mutex::new(Vec::new()));
        req.fallback = Some(FallbackModel {
            provider: Arc::new(ScriptedProvider {
                steps: Mutex::new(vec![vec![
                    ProviderEvent::TextDelta("answer".into()),
                    ProviderEvent::Done(StopReason::EndTurn),
                ]]),
                requests: backup.clone(),
            }),
            provider_id: "local".into(),
            model: "backup".into(),
            without_tools: Some(WithoutTools {
                system: "base".into(),
                message: Some((0, Message::text(Role::User, "no tools; ping"))),
            }),
        });
        let (tx, rx) = mpsc::unbounded_channel();
        RunCoordinator::new(1, Handle::current())
            .start(req, tx)
            .unwrap();
        let events = collect(rx).await;
        assert!(matches!(
            events.last().unwrap().payload,
            RunEventPayload::Completed { .. }
        ));
        let sent = sent.lock().unwrap();
        let backup = backup.lock().unwrap();
        let [request] = backup.as_slice() else {
            panic!("one fallback request: {backup:?}");
        };
        assert!(request.tools.is_empty());
        assert_eq!(
            request.messages[0],
            Message::text(Role::User, "no tools; ping")
        );
        assert_eq!(request.messages.len(), 3, "the step's call and result");
        assert_eq!(request.messages[1..], sent[1].messages[1..]);
    }

    #[tokio::test]
    async fn a_fallback_that_takes_no_tools_is_offered_none() {
        let done = || {
            vec![
                ProviderEvent::TextDelta("answer".into()),
                ProviderEvent::Done(StopReason::EndTurn),
            ]
        };
        for takes_tools in [true, false] {
            let (mut req, _) = scripted_tool_run(Vec::new(), 5);
            req.provider = Arc::new(FailingProvider { after: "" });
            req.completion.system = Some("base + tools section".into());
            let asked = req.completion.messages.clone();
            let backup = Arc::new(Mutex::new(Vec::new()));
            req.fallback = Some(FallbackModel {
                provider: Arc::new(ScriptedProvider {
                    steps: Mutex::new(vec![done()]),
                    requests: backup.clone(),
                }),
                provider_id: "local".into(),
                model: "backup".into(),
                without_tools: (!takes_tools).then(|| WithoutTools {
                    system: "base".into(),
                    message: Some((0, Message::text(Role::User, "no tools; ping"))),
                }),
            });
            let (tx, rx) = mpsc::unbounded_channel();
            RunCoordinator::new(1, Handle::current())
                .start(req, tx)
                .unwrap();
            let events = collect(rx).await;
            assert!(matches!(
                events.last().unwrap().payload,
                RunEventPayload::Completed { .. }
            ));
            let sent = backup.lock().unwrap();
            let [request] = sent.as_slice() else {
                panic!("one fallback request: {sent:?}");
            };
            assert_eq!(request.model, "backup");
            if takes_tools {
                assert_eq!(request.tools.len(), 1);
                assert_eq!(request.system.as_deref(), Some("base + tools section"));
                assert_eq!(request.messages, asked);
            } else {
                assert!(request.tools.is_empty(), "{:?}", request.tools);
                assert_eq!(request.system.as_deref(), Some("base"));
                assert_eq!(
                    request.messages,
                    [Message::text(Role::User, "no tools; ping")]
                );
            }
        }
    }

    #[tokio::test]
    async fn a_used_up_step_budget_stops_after_the_last_results() {
        let (req, requests) =
            scripted_tool_run(vec![tool_step("c1"), tool_step("c2"), tool_step("c3")], 2);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert_eq!(
            events.last().unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::StepLimit
            }
        );
        // Both budgeted steps ran their calls; the model was not asked a third time, so no
        // requested call was dropped unrun.
        assert_eq!(requests.lock().unwrap().len(), 2);
        let results: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.payload {
                RunEventPayload::ToolResult { call_id, .. } => Some(call_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(results, ["c1", "c2"]);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e.payload, RunEventPayload::Notice { .. })),
            "the stop reason explains itself; no notice"
        );
    }

    /// A provider that sends one word and then keeps the stream open for good.
    struct EndlessProvider;

    impl ModelProvider for EndlessProvider {
        fn id(&self) -> &str {
            "endless"
        }
        fn capabilities(&self) -> crate::providers::Capabilities {
            Default::default()
        }
        fn stream(
            &self,
            _request: &CompletionRequest,
            _cancel: CancellationToken,
        ) -> Result<mpsc::Receiver<ProviderEvent>> {
            let (tx, rx) = mpsc::channel(1);
            tokio::spawn(async move {
                let _ = tx.send(ProviderEvent::TextDelta("partial".into())).await;
                tx.closed().await;
            });
            Ok(rx)
        }
    }

    fn endless(time_limit: Option<Duration>) -> RunRequest {
        let mut req = request(ChatId::new(), Duration::ZERO);
        req.provider = Arc::new(EndlessProvider);
        req.time_limit = time_limit;
        req
    }

    fn end_of(events: &[RunEvent]) -> &RunEventPayload {
        assert_eq!(events.iter().filter(|e| e.payload.is_terminal()).count(), 1);
        &events.last().unwrap().payload
    }

    const TIMED_OUT: RunEventPayload = RunEventPayload::Completed {
        stop_reason: StopReason::TimeLimit,
    };

    /// The limit ends a run whose model never does, keeps what it wrote and frees its slot;
    /// the time a run waits for that slot doesn't count (#292).
    #[tokio::test(start_paused = true)]
    async fn the_time_limit_ends_a_stuck_run_and_starts_the_next() {
        let minute = Duration::from_secs(60);
        let coord = RunCoordinator::new(1, Handle::current());
        let (tx, first) = mpsc::unbounded_channel();
        coord.start(endless(Some(minute * 10)), tx).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let started = tokio::time::Instant::now();
        let (tx, second) = mpsc::unbounded_channel();
        coord.start(endless(Some(minute * 5)), tx).unwrap();

        let events = collect(first).await;
        assert_eq!(*end_of(&events), TIMED_OUT);
        assert!(events.iter().any(
            |e| matches!(&e.payload, RunEventPayload::TextDelta { text } if text == "partial")
        ));

        let events = collect(second).await;
        assert_eq!(*end_of(&events), TIMED_OUT);
        assert!(events
            .iter()
            .any(|e| matches!(e.payload, RunEventPayload::TextDelta { .. })));
        assert!(started.elapsed() >= minute * 14, "{:?}", started.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_without_a_time_limit_goes_on_until_stopped() {
        let coord = RunCoordinator::new(1, Handle::current());
        let (tx, rx) = mpsc::unbounded_channel();
        let run = coord.start(endless(None), tx).unwrap();
        tokio::time::sleep(Duration::from_secs(7 * 24 * 3600)).await;
        assert!(coord.cancel(run));
        assert_eq!(*end_of(&collect(rx).await), RunEventPayload::Cancelled);
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_a_run_before_its_time_limit_is_a_cancel() {
        let coord = RunCoordinator::new(1, Handle::current());
        let (tx, rx) = mpsc::unbounded_channel();
        let run = coord
            .start(endless(Some(Duration::from_secs(60))), tx)
            .unwrap();
        tokio::time::sleep(Duration::from_secs(59)).await;
        assert!(coord.cancel(run));
        assert_eq!(*end_of(&collect(rx).await), RunEventPayload::Cancelled);
    }

    /// A tool call that is running at the limit is ended like one the user stopped.
    #[tokio::test(start_paused = true)]
    async fn the_time_limit_ends_a_running_tool_call() {
        struct StuckHost;
        impl ToolHost for StuckHost {
            fn policy(&self, _server_id: &str, _tool: &str) -> ToolPolicy {
                ToolPolicy::AlwaysAllow
            }
            fn set_policy(&self, _server_id: &str, _tool: &str, _policy: ToolPolicy) {}
            fn call(
                &self,
                _server_id: &str,
                _tool: &str,
                _arguments: Value,
                _cancel: CancellationToken,
            ) -> ToolFuture {
                Box::pin(std::future::pending())
            }
        }
        let (mut req, _) = scripted_tool_run(vec![tool_step("c1")], 5);
        let mut namer = crate::agent::tools::ToolNamer::new();
        let entry = crate::agent::tools::tests::entry("fs", "read", "Read", &mut namer);
        req.tools = Some(RunTools::new(
            Arc::new(StuckHost),
            vec![entry],
            false,
            5,
            &[],
            8192,
        ));
        req.time_limit = Some(Duration::from_secs(60));
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert_eq!(*end_of(&events), TIMED_OUT);
        assert!(events.iter().any(|e| matches!(
            &e.payload,
            RunEventPayload::ToolResult {
                status: ToolCallStatus::Cancelled,
                ..
            }
        )));
    }

    /// Waiting for an approval counts towards the limit, which can end the run before the
    /// approval times out. The call never runs, not even if it is allowed afterwards.
    #[tokio::test(start_paused = true)]
    async fn the_time_limit_ends_a_run_waiting_for_approval() {
        let (mut req, _) = scripted_tool_run(vec![tool_step("c1")], 5);
        let mut namer = crate::agent::tools::ToolNamer::new();
        let entry = crate::agent::tools::tests::entry("fs", "read", "Read", &mut namer);
        let host = Arc::new(RefusingHost::default());
        req.tools = Some(RunTools::new(
            host.clone(),
            vec![entry],
            false,
            5,
            &[],
            8192,
        ));
        let limit = APPROVAL_TIMEOUT / 3;
        req.time_limit = Some(limit);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        let started = tokio::time::Instant::now();
        let run = coord.start(req, tx).unwrap();
        let events = collect(rx).await;

        assert_eq!(*end_of(&events), TIMED_OUT);
        assert!(started.elapsed() >= limit && started.elapsed() < APPROVAL_TIMEOUT);
        let asked = RunEventPayload::Phase {
            phase: RunPhase::AwaitingApproval,
        };
        assert!(events.iter().any(|e| e.payload == asked));
        let results: Vec<_> = events
            .iter()
            .filter_map(|e| match &e.payload {
                RunEventPayload::ToolResult { status, .. } => Some(*status),
                _ => None,
            })
            .collect();
        assert_eq!(results, [ToolCallStatus::Cancelled]);
        assert!(!coord.resolve_approval(run, "c1", ApprovalDecision::AllowOnce));
        assert_eq!(host.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_reply_that_finishes_within_the_budget_ends_normally() {
        let done = vec![
            ProviderEvent::TextDelta("all done".into()),
            ProviderEvent::Done(StopReason::EndTurn),
        ];
        let (req, requests) = scripted_tool_run(vec![tool_step("c1"), done], 2);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert_eq!(
            events.last().unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::EndTurn
            }
        );
        assert_eq!(requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_zero_step_budget_still_allows_one_step() {
        let (req, requests) = scripted_tool_run(vec![tool_step("c1"), tool_step("c2")], 0);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert_eq!(
            events.last().unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::StepLimit
            }
        );
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_step_cut_off_by_a_token_limit_never_runs_its_calls() {
        // Adapters like Anthropic's close a tool_use block cut off mid-arguments as a call.
        let cut = vec![
            ProviderEvent::ReasoningDelta("I will call the tool".into()),
            ProviderEvent::ToolCall {
                id: "c1".into(),
                name: "fs__read".into(),
                arguments: "{\"path\": \"a.t".into(),
            },
            ProviderEvent::Done(StopReason::MaxTokens),
        ];
        let (req, requests) = scripted_tool_run(vec![cut], 5);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert_eq!(
            events.last().unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::TruncatedToolCall
            }
        );
        assert_eq!(requests.lock().unwrap().len(), 1);
        assert!(!events.iter().any(|e| matches!(
            e.payload,
            RunEventPayload::ToolCall { .. } | RunEventPayload::ToolResult { .. }
        )));
    }

    #[tokio::test]
    async fn a_call_being_written_is_announced_by_its_display_name() {
        let started = |name: &str| ProviderEvent::ToolCallStarted { name: name.into() };
        let steps = vec![
            vec![
                ProviderEvent::ReasoningDelta("plan".into()),
                started("fs__read"),
                ProviderEvent::ToolCall {
                    id: "c1".into(),
                    name: "fs__read".into(),
                    arguments: "{}".into(),
                },
                ProviderEvent::Done(StopReason::ToolUse),
            ],
            // Not a tool of this run: named as the model wrote it.
            vec![started("nope"), ProviderEvent::Done(StopReason::MaxTokens)],
        ];
        let (req, requests) = scripted_tool_run(steps, 5);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let payloads: Vec<_> = collect(rx).await.into_iter().map(|e| e.payload).collect();
        let at = |p: &RunEventPayload| payloads.iter().position(|x| x == p).unwrap();
        let read = at(&RunEventPayload::ToolCallStarted {
            name: "fs__read".into(),
            server: Some("fs".into()),
            tool: "read".into(),
        });
        // Reasoning still buffered is sent first, so the status always follows it.
        assert!(
            at(&RunEventPayload::ThinkingDelta {
                text: "plan".into()
            }) < read
        );
        let call = payloads
            .iter()
            .position(|p| matches!(p, RunEventPayload::ToolCall { .. }))
            .unwrap();
        assert!(read < call);
        at(&RunEventPayload::ToolCallStarted {
            name: "nope".into(),
            server: None,
            tool: "nope".into(),
        });
        // Never part of what the model is sent.
        let sent = format!("{:?}", requests.lock().unwrap()[1].messages);
        assert_eq!(sent.matches("ToolCall {").count(), 1, "{sent}");
    }

    /// A call that was only announced has shown nothing a retry would repeat.
    #[tokio::test]
    async fn a_failure_while_a_call_is_written_still_goes_to_the_fallback() {
        let broken = vec![
            ProviderEvent::ToolCallStarted {
                name: "fs__read".into(),
            },
            ProviderEvent::Error("connection reset".into()),
        ];
        let (mut req, _) = scripted_tool_run(vec![broken], 5);
        req.fallback = fallback();
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert!(events
            .iter()
            .any(|e| matches!(e.payload, RunEventPayload::ModelSwitched { .. })));
        assert!(matches!(
            events.last().unwrap().payload,
            RunEventPayload::Completed { .. }
        ));
    }

    #[tokio::test]
    async fn an_oversized_call_is_refused_and_the_next_one_still_runs() {
        let call = |id: &str, arguments: String| ProviderEvent::ToolCall {
            id: id.into(),
            name: "fs__read".into(),
            arguments,
        };
        let first = vec![
            // Whitespace alone would otherwise pass for "no arguments".
            call("big", " ".repeat(MAX_TOOL_ARG_BYTES + 1)),
            call("ok", "{}".into()),
            ProviderEvent::Done(StopReason::ToolUse),
        ];
        let done = vec![
            ProviderEvent::TextDelta("done".into()),
            ProviderEvent::Done(StopReason::EndTurn),
        ];
        let (req, _) = scripted_tool_run(vec![first, done], 5);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let results: Vec<_> = collect(rx)
            .await
            .into_iter()
            .filter_map(|e| match e.payload {
                RunEventPayload::ToolResult {
                    call_id,
                    content,
                    is_error,
                    ..
                } => Some((call_id, content.to_string(), is_error)),
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 2);
        assert_eq!((results[0].0.as_str(), results[0].2), ("big", true));
        assert!(results[0].1.contains("too large"), "{}", results[0].1);
        assert_eq!((results[1].0.as_str(), results[1].2), ("ok", false));
    }

    #[tokio::test]
    async fn a_cut_off_step_without_calls_keeps_max_tokens() {
        let cut = vec![
            ProviderEvent::TextDelta("partial".into()),
            ProviderEvent::Done(StopReason::MaxTokens),
        ];
        let (req, _) = scripted_tool_run(vec![cut], 5);
        let (tx, rx) = mpsc::unbounded_channel();
        let coord = RunCoordinator::new(1, Handle::current());
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        assert_eq!(
            events.last().unwrap().payload,
            RunEventPayload::Completed {
                stop_reason: StopReason::MaxTokens
            }
        );
    }

    /// A host whose policy can be tightened while an approval prompt is open. Calling it
    /// changes `target`, which the pending-approval test uses as proof the write did not run.
    struct FlipHost {
        policy: Mutex<ToolPolicy>,
        target: std::path::PathBuf,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl ToolHost for FlipHost {
        fn policy(&self, _: &str, _: &str) -> ToolPolicy {
            *self.policy.lock().unwrap()
        }
        fn set_policy(&self, _: &str, _: &str, policy: ToolPolicy) {
            *self.policy.lock().unwrap() = policy;
        }
        fn call(&self, _: &str, _: &str, _: Value, _: CancellationToken) -> ToolFuture {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let target = self.target.clone();
            Box::pin(async move {
                std::fs::write(target, "changed").unwrap();
                ToolOutput::text("written", false)
            })
        }
    }

    #[tokio::test]
    async fn approval_recheck_blocks_a_write_after_permission_is_turned_off() {
        use crate::agent::tools::tests as tool_tests;
        let mut namer = crate::agent::tools::ToolNamer::new();
        let entry = tool_tests::entry("fs", "write", "Write a file", &mut namer);
        let exposed = entry.spec.name.clone();
        let target =
            std::env::temp_dir().join(format!("opengent-approval-{}", uuid::Uuid::new_v4()));
        std::fs::write(&target, "original").unwrap();
        let host = Arc::new(FlipHost {
            policy: Mutex::new(ToolPolicy::Ask),
            target: target.clone(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let mut tools = Some(RunTools::new(
            host.clone(),
            vec![entry],
            false,
            5,
            &[],
            8192,
        ));
        let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut emitter =
            RunEmitter::new(tx, ChatId::new(), RunId::new(), EmitterConfig::default());
        let cancel = CancellationToken::new();
        let mut first = true;
        let call = ToolCallInfo {
            id: "approval-call".into(),
            name: exposed,
            server: None,
            tool: String::new(),
            arguments: serde_json::json!({}),
        };
        let mut asking = Asking::none();
        let pending = execute_call(
            &call,
            &mut tools,
            &approvals,
            &mut asking,
            &mut emitter,
            &cancel,
            &mut first,
        );
        tokio::pin!(pending);
        let approval = loop {
            if let Some(a) = approvals.lock().unwrap().remove("approval-call") {
                break a;
            }
            tokio::select! {
                _end = &mut pending => panic!("call finished before approval"),
                _ = tokio::task::yield_now() => {}
            }
        };
        *host.policy.lock().unwrap() = ToolPolicy::Block;
        approval.tx.send(ApprovalDecision::AllowOnce).unwrap();
        let end = pending.await;
        assert!(matches!(
            end,
            CallEnd::Emit {
                is_error: true,
                status: ToolCallStatus::Blocked,
                ..
            }
        ));
        assert_eq!(host.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");
        let _ = std::fs::remove_file(&target);
    }

    /// Asks before every call, and refuses one whose arguments say `"refuse": true` the
    /// first time it sees them, as `run_command` does for a granted folder's `@name`.
    #[derive(Default)]
    struct RefusingHost {
        calls: std::sync::atomic::AtomicUsize,
        seen: Mutex<HashSet<String>>,
    }

    impl ToolHost for RefusingHost {
        fn policy(&self, _: &str, _: &str) -> ToolPolicy {
            ToolPolicy::Ask
        }
        fn set_policy(&self, _: &str, _: &str, _: ToolPolicy) {}
        fn refusal(&self, _: &str, _: &str, arguments: &Value) -> Option<String> {
            let first = self.seen.lock().unwrap().insert(arguments.to_string());
            (arguments["refuse"] == true && first).then(|| "Not run: use `workdir`.".into())
        }
        fn call(&self, _: &str, _: &str, _: Value, _: CancellationToken) -> ToolFuture {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { ToolOutput::text("ran", false) })
        }
    }

    /// A call the host refuses ends with the refusal before the user is asked (#247); sent
    /// again, it is put to the user like any other call.
    #[tokio::test]
    async fn a_refused_call_is_never_put_to_the_user_but_its_retry_is() {
        use crate::agent::tools::tests as tool_tests;
        let mut namer = crate::agent::tools::ToolNamer::new();
        let entry = tool_tests::entry("fs", "run", "Run", &mut namer);
        let host = Arc::new(RefusingHost::default());
        let mut tools = Some(RunTools::new(
            host.clone(),
            vec![entry.clone()],
            false,
            5,
            &[],
            8192,
        ));
        let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut emitter =
            RunEmitter::new(tx, ChatId::new(), RunId::new(), EmitterConfig::default());
        let cancel = CancellationToken::new();
        let call = ToolCallInfo {
            id: "refused-call".into(),
            name: entry.spec.name.clone(),
            server: None,
            tool: String::new(),
            arguments: serde_json::json!({ "refuse": true }),
        };
        let end = execute_call(
            &call,
            &mut tools,
            &approvals,
            &mut Asking::none(),
            &mut emitter,
            &cancel,
            &mut true,
        )
        .await;
        let CallEnd::Refused { content } = end else {
            panic!("not refused");
        };
        assert_eq!(content[0]["text"], "Not run: use `workdir`.");
        assert!(approvals.lock().unwrap().is_empty());
        assert_eq!(host.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // The retry waits for the user's answer, and runs once allowed.
        let mut asking = Asking::none();
        let mut first = true;
        let retry = execute_call(
            &call,
            &mut tools,
            &approvals,
            &mut asking,
            &mut emitter,
            &cancel,
            &mut first,
        );
        tokio::pin!(retry);
        let approval = loop {
            if let Some(a) = approvals.lock().unwrap().remove("refused-call") {
                break a;
            }
            tokio::select! {
                _end = &mut retry => panic!("the retry ran without approval"),
                _ = tokio::task::yield_now() => {}
            }
        };
        approval.tx.send(ApprovalDecision::AllowOnce).unwrap();
        assert!(matches!(
            retry.await,
            CallEnd::Emit {
                is_error: false,
                status: ToolCallStatus::Completed,
                ..
            }
        ));
        assert_eq!(host.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Asks two questions while it runs and returns the answers; gives up on the second
    /// after a moment, as a command that ends while it waits.
    struct AskingHost {
        asks: crate::agent::RunAsks,
    }

    impl ToolHost for AskingHost {
        fn policy(&self, _: &str, _: &str) -> ToolPolicy {
            ToolPolicy::AlwaysAllow
        }
        fn set_policy(&self, _: &str, _: &str, _: ToolPolicy) {}
        fn call(&self, _: &str, _: &str, _: Value, _: CancellationToken) -> ToolFuture {
            let asks = self.asks.clone();
            Box::pin(async move {
                let question = |host: &str, port| Question::Network {
                    host: host.into(),
                    port,
                };
                let first = asks.ask(question("one.test", 443)).await;
                let second = tokio::time::timeout(
                    Duration::from_millis(200),
                    asks.ask(question("two.test", 8080)),
                )
                .await
                .ok()
                .flatten();
                ToolOutput::text(format!("{first:?} {second:?}"), false)
            })
        }
    }

    #[tokio::test]
    async fn questions_asked_during_a_call_are_announced_answered_and_closed() {
        use crate::agent::tools::tests as tool_tests;
        let mut namer = crate::agent::tools::ToolNamer::new();
        let entry = tool_tests::entry("srv", "fetch", "Fetch", &mut namer);
        let exposed = entry.spec.name.clone();
        let (asks, inbox) = crate::agent::RunAsks::interactive();
        let mut tools = Some(RunTools::new(
            Arc::new(AskingHost { asks }),
            vec![entry],
            false,
            5,
            &[],
            8192,
        ));
        let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
        let (answer, answers) = mpsc::unbounded_channel();
        let ids: Arc<Mutex<HashSet<String>>> = Arc::default();
        let mut asking = Asking {
            inbox: Some(inbox),
            ids: ids.clone(),
            answers,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut emitter =
            RunEmitter::new(tx, ChatId::new(), RunId::new(), EmitterConfig::default());
        let cancel = CancellationToken::new();
        let mut first = true;
        let call = ToolCallInfo {
            id: "fetch-call".into(),
            name: exposed,
            server: None,
            tool: String::new(),
            arguments: serde_json::json!({}),
        };
        let pending = execute_call(
            &call,
            &mut tools,
            &approvals,
            &mut asking,
            &mut emitter,
            &cancel,
            &mut first,
        );
        tokio::pin!(pending);
        let id = loop {
            tokio::select! {
                _ = &mut pending => panic!("finished before asking"),
                ev = rx.recv() => {
                    if let RunEventPayload::NetworkAsk { call_id, id, host, port } = ev.unwrap().payload {
                        assert_eq!((call_id.as_str(), host.as_str(), port), ("fetch-call", "one.test", 443));
                        break id;
                    }
                }
            }
        };
        // As `resolve_ask` does.
        assert!(ids.lock().unwrap().remove(&id));
        answer
            .send((id.clone(), ApprovalDecision::AllowOnce))
            .unwrap();
        // The second question is never answered: it closes when the call ends.
        let CallEnd::Emit { content, .. } = pending.await else {
            panic!("aborted");
        };
        assert_eq!(content[0]["text"], "Some(AllowOnce) None");
        assert!(ids.lock().unwrap().is_empty());
        let mut asked = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            match ev.payload {
                RunEventPayload::NetworkAsk { host, .. } => asked.push(format!("ask {host}")),
                RunEventPayload::AskClosed {
                    call_id,
                    id: closed,
                    decision,
                } => {
                    assert_eq!(call_id, "fetch-call");
                    asked.push(format!("closed {} {decision:?}", closed == id));
                }
                _ => {}
            }
        }
        assert_eq!(
            asked,
            [
                "closed true Some(AllowOnce)",
                "ask two.test",
                "closed false None"
            ]
        );
    }

    #[tokio::test]
    async fn malformed_arguments_never_reach_the_tool() {
        use crate::agent::tools::tests as tool_tests;
        let mut namer = crate::agent::tools::ToolNamer::new();
        let catalog = vec![tool_tests::entry("fs", "read", "Read", &mut namer)];
        let mut tools = Some(RunTools::new(
            Arc::new(tool_tests::NoopHost),
            catalog,
            false,
            5,
            &[],
            8192,
        ));
        let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut emitter =
            RunEmitter::new(tx, ChatId::new(), RunId::new(), EmitterConfig::default());
        let cancel = CancellationToken::new();
        let mut first = true;
        let call = ToolCallInfo {
            id: "c1".into(),
            name: "fs__read".into(),
            server: Some("fs".into()),
            tool: "read".into(),
            arguments: Value::String("this is not json".into()),
        };
        // A non-object argument blob must fail before policy/approval/host dispatch —
        // otherwise the tool would run with silently-empty arguments.
        let end = execute_call(
            &call,
            &mut tools,
            &approvals,
            &mut Asking::none(),
            &mut emitter,
            &cancel,
            &mut first,
        )
        .await;
        assert!(matches!(
            end,
            CallEnd::Emit {
                is_error: true,
                status: ToolCallStatus::Failed,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn disabled_tools_are_reported_as_disabled_not_unknown() {
        use crate::agent::tools::tests as tool_tests;
        let mut namer = crate::agent::tools::ToolNamer::new();
        let catalog = vec![tool_tests::entry("fs", "read", "Read", &mut namer)];
        // On-demand: the "not loaded, call find_tools" hint must not apply to disabled tools.
        let mut tools = Some(
            RunTools::new(Arc::new(tool_tests::NoopHost), catalog, true, 5, &[], 8192)
                .with_disabled(["fs__delete".to_owned()]),
        );
        let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut emitter =
            RunEmitter::new(tx, ChatId::new(), RunId::new(), EmitterConfig::default());
        let cancel = CancellationToken::new();
        let mut first = true;
        let call = |name: &str| ToolCallInfo {
            id: "c1".into(),
            name: name.into(),
            server: None,
            tool: String::new(),
            arguments: Value::Null,
        };
        let disabled = call("fs__delete");
        match execute_call(
            &disabled,
            &mut tools,
            &approvals,
            &mut Asking::none(),
            &mut emitter,
            &cancel,
            &mut first,
        )
        .await
        {
            CallEnd::Emit {
                status: ToolCallStatus::Blocked,
                content,
                ..
            } => assert!(content.to_string().contains("disabled by the user")),
            _ => panic!("disabled tool must be Blocked"),
        }
        // A real but not-yet-loaded tool is loaded on the spot so the retry carries its
        // definition; the result is not an error and marks the tool as loaded.
        let unloaded = call("fs__read");
        match execute_call(
            &unloaded,
            &mut tools,
            &approvals,
            &mut Asking::none(),
            &mut emitter,
            &cancel,
            &mut first,
        )
        .await
        {
            CallEnd::Emit {
                status: ToolCallStatus::Completed,
                is_error: false,
                content,
            } => {
                assert!(content.to_string().contains("now loaded"), "{content}");
                assert!(
                    content
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|p| p.get("type").and_then(Value::as_str) == Some(LOADED_TOOLS_PART)),
                    "result must carry the loaded_tools part for history restore"
                );
            }
            _ => panic!("a catalog hit must auto-load, not fail"),
        }
        assert!(
            tools
                .as_ref()
                .unwrap()
                .specs()
                .iter()
                .any(|s| s.name == "fs__read"),
            "the loaded tool is offered on the next step"
        );
        // A genuinely unknown name still fails with a find_tools hint.
        let unknown = call("fs__nonexistent_tool");
        match execute_call(
            &unknown,
            &mut tools,
            &approvals,
            &mut Asking::none(),
            &mut emitter,
            &cancel,
            &mut first,
        )
        .await
        {
            CallEnd::Emit {
                status: ToolCallStatus::Failed,
                content,
                ..
            } => assert!(content.to_string().contains("find_tools")),
            _ => panic!("unknown tool must fail with a find_tools hint"),
        }
    }

    #[tokio::test]
    async fn whitespace_only_reasoning_produces_no_thinking_deltas() {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = ScriptedProvider {
            steps: Mutex::new(vec![vec![
                ProviderEvent::ReasoningDelta("\n  \n".into()),
                ProviderEvent::ReasoningDelta("real thought".into()),
                ProviderEvent::ReasoningDelta(" ".into()),
                ProviderEvent::TextDelta("answer".into()),
                ProviderEvent::Done(StopReason::EndTurn),
            ]]),
            requests: requests.clone(),
        };
        let mut req = request(ChatId::new(), Duration::ZERO);
        req.provider = Arc::new(provider);
        let coord = RunCoordinator::new(1, Handle::current());
        let (tx, rx) = mpsc::unbounded_channel();
        coord.start(req, tx).unwrap();
        let events = collect(rx).await;
        let thinking: String = events
            .iter()
            .filter_map(|e| match &e.payload {
                RunEventPayload::ThinkingDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        // Leading whitespace-only deltas are dropped; whitespace after real content is kept.
        assert_eq!(thinking, "real thought ");
    }

    #[tokio::test]
    async fn dropped_sink_cancels_run() {
        let coord = RunCoordinator::new(1, Handle::current());
        let (tx, rx) = mpsc::unbounded_channel();
        coord
            .start(request(ChatId::new(), Duration::from_millis(5)), tx)
            .unwrap();
        drop(rx);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(coord.active_count(), 0);
    }
}
