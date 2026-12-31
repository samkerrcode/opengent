//! The built-in tools' `ToolHost` for one run, and their view in a permission scope. Two
//! groups share it: the native file tools (`builtin:native`) and the artifact tools
//! (`builtin:artifacts`), each with its own Settings section and scope entry.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::command::{self, NetworkUse, RUN_COMMAND};
use super::files::{self, ToolDef, PREVIEW_DATA};
use super::network::RunNetwork;
use super::paths::{Root, Roots};
use super::search::SEARCH_FILES;
use super::workspace::{input_path, Workspace};
use super::{NativeTools, ARTIFACTS_SERVER_ID, NATIVE_DISPLAY_NAME, NATIVE_SERVER_ID, TOOLS};
use crate::agent::context::InputPaths;
use crate::agent::tools::{
    definitions_tokens, CallPolicy, ToolEntry, ToolFuture, ToolHost, ToolOutput,
};
use crate::artifacts::{
    self, canvas, tool as chart_tool, ArtifactPayload, ARTIFACTS_DISPLAY_NAME, SHOW_CANVAS,
    SHOW_CHART,
};
use crate::domain::{ChatId, ToolPolicy};
use crate::mcp::{McpManager, PermissionScope, ScopePolicies, ScopedServerView, ScopedToolView};
use crate::providers::ToolSpec;
use crate::sandbox::proxy::{Proxy, SystemUpstream};
use crate::settings::{NativeToolsSettings, Settings, SettingsStore};
use crate::storage::{self, AttachmentMeta, AttachmentStore, Db};

/// What the model is told about the built-in tools.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BuiltinBrief {
    /// Set when the native file tools are offered (or all turned off) in this run.
    pub native: Option<NativeBrief>,
    /// Set when the artifact tools are offered (or all turned off) in this run.
    pub artifacts: Option<ArtifactsBrief>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NativeBrief {
    /// `(alias, writable)` of each granted folder.
    pub folders: Vec<(String, bool)>,
    pub tool_count: usize,
    /// `search_files` is offered.
    pub search: bool,
    /// Native tools turned off in this scope.
    pub disabled: Vec<String>,
    /// `run_command` is offered; `Some(true)` when a sandbox confines it.
    pub commands: Option<bool>,
    /// What confined commands may reach on the network; `None` when they get none (it's
    /// off, or this computer's sandbox was found unable to hold a command to a proxy).
    pub network: Option<NetworkBrief>,
}

/// What the model is told about commands' network access.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkBrief {
    /// The chat's or agent's allowed domains, then Settings', the newest first in each: the
    /// model is shown only so many. Without those that a blocked entry closes.
    pub allowed: Vec<String>,
    /// The user is asked about other domains while the command waits.
    pub asks: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArtifactsBrief {
    /// `show_chart` is offered.
    pub chart: bool,
    /// It accepts `data_file` (native tools are on for the run and `preview_data` isn't disabled).
    pub data_file: bool,
    /// `show_canvas` is offered.
    pub canvas: bool,
    /// Artifact tools turned off in this scope.
    pub disabled: Vec<String>,
}

impl BuiltinBrief {
    pub fn disabled(&self) -> impl Iterator<Item = &String> {
        let native = self.native.iter().flat_map(|n| &n.disabled);
        native.chain(self.artifacts.iter().flat_map(|a| &a.disabled))
    }
}

/// A group of built-in tools: its scope id, label, tools and Settings section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    Native,
    Artifacts,
}

impl Group {
    pub fn of(server_id: &str) -> Option<Self> {
        match server_id {
            NATIVE_SERVER_ID => Some(Self::Native),
            ARTIFACTS_SERVER_ID => Some(Self::Artifacts),
            _ => None,
        }
    }

    pub fn server_id(self) -> &'static str {
        match self {
            Self::Native => NATIVE_SERVER_ID,
            Self::Artifacts => ARTIFACTS_SERVER_ID,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Native => NATIVE_DISPLAY_NAME,
            Self::Artifacts => ARTIFACTS_DISPLAY_NAME,
        }
    }

    pub fn tools(self) -> &'static [ToolDef] {
        match self {
            Self::Native => &TOOLS,
            Self::Artifacts => &chart_tool::TOOLS,
        }
    }

    pub fn def(self, tool: &str) -> Option<&'static ToolDef> {
        match self {
            Self::Native => super::def(tool),
            Self::Artifacts => chart_tool::def(tool),
        }
    }

    /// On in Settings, and the global policy of `tool` there.
    pub fn global(self, settings: &Settings, tool: &str) -> (bool, ToolPolicy) {
        match self {
            Self::Native => (
                settings.native_tools.enabled,
                settings.native_tools.policy(tool),
            ),
            Self::Artifacts => (settings.artifacts.enabled, settings.artifacts.policy(tool)),
        }
    }
}

struct Inner {
    native: Arc<NativeTools>,
    attachments: Arc<AttachmentStore>,
    db: Db,
    chat_id: ChatId,
    /// The native tools were on when the run started (folders were validated).
    native_ready: bool,
    folders: Vec<Root>,
    inputs: Vec<AttachmentMeta>,
    result_cap: usize,
    /// Set at run start (`place_inputs`) or by the run's first call: the workspace exists
    /// and inputs were copied.
    prepared: Mutex<Option<Prepared>>,
    /// What the run's commands may reach on the network.
    network: Arc<RunNetwork>,
    /// Commands refused once for naming a granted folder; the same call again runs.
    alias_refusals: command::AliasRefusals,
}

/// A run's workspace, once made: its roots and where each attachment was placed.
struct Prepared {
    roots: Arc<Roots>,
    /// How commands' results show the roots' host paths; built once, with the roots.
    scrub: Arc<command::PathScrub>,
    /// Workspace-relative `inputs/…` path of each placed attachment, by attachment id.
    inputs: Arc<InputPaths>,
}

impl Inner {
    /// The run's roots and input paths. The caller holds this chat's workspace lifecycle
    /// read lock, so deletion cannot remove the directory while a blocking filesystem
    /// operation uses it.
    fn prepare(&self, cancel: &CancellationToken) -> crate::Result<(Arc<Roots>, Arc<InputPaths>)> {
        let mut guard = self.prepared.lock().expect("roots lock");
        if let Some(p) = guard.as_ref() {
            return Ok((p.roots.clone(), p.inputs.clone()));
        }
        let workspace = self.native.open_workspace(self.chat_id)?;
        let inputs = self.place(&workspace, cancel);
        if cancel.is_cancelled() {
            return Err(crate::Error::InvalidInput("cancelled".into()));
        }
        let roots = Arc::new(Roots {
            workspace: Root {
                alias: None,
                path: workspace.path().to_path_buf(),
                writable: true,
            },
            folders: self.folders.clone(),
        });
        let inputs = Arc::new(inputs);
        let scrub = Arc::new(command::PathScrub::new(&roots, self.native.data_root()));
        *guard = Some(Prepared {
            roots: roots.clone(),
            scrub,
            inputs: inputs.clone(),
        });
        Ok((roots, inputs))
    }

    /// The scrub built with `roots`, or one built now for roots that weren't prepared here.
    fn scrub(&self, roots: &Roots) -> Arc<command::PathScrub> {
        let guard = self.prepared.lock().expect("roots lock");
        match guard.as_ref() {
            Some(p) if std::ptr::eq(p.roots.as_ref(), roots) => p.scrub.clone(),
            _ => Arc::new(command::PathScrub::new(roots, self.native.data_root())),
        }
    }

    fn roots(&self, cancel: &CancellationToken) -> crate::Result<Arc<Roots>> {
        self.prepare(cancel).map(|(roots, _)| roots)
    }

    /// Copies the chat's attachments into `inputs/` under the names recorded for this chat
    /// (new ones get a name, recorded for later turns). Without the recorded names nothing
    /// is copied: a guessed name could differ from the one an earlier turn was shown.
    /// A path is returned only once its name is recorded, so a path the model has been
    /// shown is always the one later turns show too.
    fn place(&self, workspace: &Workspace, cancel: &CancellationToken) -> InputPaths {
        if self.inputs.is_empty() {
            return InputPaths::new();
        }
        let started = std::time::Instant::now();
        let (store, chat_id) = (self.attachments.clone(), self.chat_id);
        let known = match self
            .db
            .call_blocking(move |c| store.input_names(c, chat_id))
        {
            Ok(known) => known,
            Err(e) => {
                tracing::warn!(error = %e, "couldn't read the workspace's input names");
                return InputPaths::new();
            }
        };
        let mut placed = workspace.copy_inputs(&self.inputs, &known, &self.attachments, cancel);
        let added: Vec<(String, String)> = placed
            .iter()
            .filter(|(id, _)| !known.contains_key(*id))
            .map(|(id, name)| (id.clone(), name.clone()))
            .collect();
        if !added.is_empty() {
            let store = self.attachments.clone();
            let ids: Vec<String> = added.iter().map(|(id, _)| id.clone()).collect();
            // The copies stay; unrecorded, they get no path this run. The next run finds
            // the same bytes under the same name (the model wasn't pointed at them) and
            // records them then.
            if let Err(e) = self
                .db
                .call_blocking(move |c| store.record_input_names(c, chat_id, &added))
            {
                tracing::warn!(error = %e, "couldn't record the workspace's input names");
                for id in ids {
                    placed.remove(&id);
                }
            }
        }
        tracing::debug!(
            inputs = self.inputs.len(),
            placed = placed.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "placed the chat's attachments in its workspace"
        );
        placed
            .into_iter()
            .map(|(id, name)| (id, input_path(&name)))
            .collect()
    }
}

/// Runs the built-in tools for one run. Policies resolve in the run's scope at every
/// dispatch, with Settings read live (a group turned off = its tools blocked).
#[derive(Clone)]
pub(crate) struct BuiltinHost {
    inner: Arc<Inner>,
    settings: Arc<SettingsStore>,
    mcp: Arc<McpManager>,
    scope: PermissionScope,
}

/// What a built-in call returns before it becomes a `ToolOutput`.
enum Ran {
    Text(String),
    Parts(Value),
}

impl BuiltinHost {
    /// `native_ready` says whether the native tools were on at run start; `folders` are
    /// the run's validated granted folders (empty otherwise); `network` is what its
    /// commands may reach.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        native: Arc<NativeTools>,
        attachments: Arc<AttachmentStore>,
        db: Db,
        settings: Arc<SettingsStore>,
        mcp: Arc<McpManager>,
        chat_id: ChatId,
        scope: PermissionScope,
        native_ready: bool,
        folders: Vec<Root>,
        inputs: Vec<AttachmentMeta>,
        result_cap: usize,
        network: RunNetwork,
    ) -> Self {
        let network = Arc::new(network);
        Self {
            inner: Arc::new(Inner {
                native,
                attachments,
                db,
                chat_id,
                native_ready,
                folders,
                inputs,
                result_cap,
                prepared: Mutex::new(None),
                network,
                alias_refusals: command::AliasRefusals::default(),
            }),
            settings,
            mcp,
            scope,
        }
    }

    /// Makes the workspace and copies the chat's attachments into it before the run's
    /// first request, so their paths can be shown to the model. Call it only when the
    /// native tools are offered to the run. Best effort: on failure no paths are given,
    /// and the first tool call tries again. A chat without attachments is left alone: its
    /// workspace is made by the first tool call, if there is one.
    pub async fn place_inputs(&self) -> Arc<InputPaths> {
        if self.inner.inputs.is_empty() {
            return Arc::default();
        }
        let inner = self.inner.clone();
        let native = inner.native.clone();
        let chat_id = inner.chat_id;
        let lock = native.workspace_lock(chat_id);
        let placed = tokio::task::spawn_blocking(move || {
            let _read = lock.read().expect("workspace lock poisoned");
            inner.prepare(&CancellationToken::new())
        })
        .await;
        native.release_workspace_lock(chat_id);
        match placed {
            Ok(Ok((_, inputs))) => inputs,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "couldn't prepare the chat workspace");
                Arc::default()
            }
            Err(_) => Arc::default(),
        }
    }

    /// Whether `tool` exists for this run at all, before any policy: `run_command` only
    /// while commands are allowed (a sandbox enforces them, or the user opted in to running
    /// them unsandboxed). An unavailable tool is hidden, not reported as disabled.
    fn available(&self, group: Group, settings: &Settings, tool: &str) -> bool {
        !(group == Group::Native
            && tool == RUN_COMMAND
            && !self.inner.native.commands_allowed(&settings.native_tools))
    }

    /// `run_command` is offered to this run right now (the chart error suggests it then).
    fn commands_offered(&self) -> bool {
        self.policy(NATIVE_SERVER_ID, RUN_COMMAND) != ToolPolicy::Block
    }

    /// A group's offered entries and the names it reports as disabled — `None` when the
    /// group is off in Settings or the scope doesn't use it.
    fn group_catalog(
        &self,
        group: Group,
        settings: &Settings,
        policies: &ScopePolicies,
        parameters: impl Fn(&ToolDef) -> Value,
    ) -> Option<(Vec<ToolEntry>, Vec<String>)> {
        if group == Group::Native && !self.inner.native_ready {
            return None;
        }
        if !group.global(settings, "").0 || !policies.allows_server(group.server_id()) {
            return None;
        }
        let mut entries = Vec::new();
        let mut disabled = Vec::new();
        for t in group.tools() {
            if !self.available(group, settings, t.name) {
                continue;
            }
            let global = group.global(settings, t.name).1;
            let Some(r) = policies.resolve(group.server_id(), t.name, global) else {
                continue;
            };
            if r.policy == ToolPolicy::Block {
                disabled.push(t.name.to_owned());
                continue;
            }
            let spec = ToolSpec {
                name: t.name.into(),
                description: t.description.into(),
                parameters: parameters(t),
            };
            let def_tokens = definitions_tokens([&spec]);
            entries.push(ToolEntry {
                spec,
                server_id: group.server_id().into(),
                server_name: group.name().into(),
                tool: t.name.into(),
                def_tokens,
            });
        }
        (!entries.is_empty() || !disabled.is_empty()).then_some((entries, disabled))
    }

    /// Why `show_chart` can't read a `data_file` in this run, or `None` when it can: the
    /// native tools are on for the run and `preview_data` (the read the file input stands in
    /// for) isn't disabled. Whether the call asks first is `policy_for_call`'s to say.
    fn file_refusal(&self) -> Option<&'static str> {
        if !self.inner.native_ready {
            return Some(
                "`data_file` needs native tools, which aren't on for this chat; pass the \
                 values as inline `series`",
            );
        }
        match self.policy(NATIVE_SERVER_ID, PREVIEW_DATA) {
            ToolPolicy::AlwaysAllow | ToolPolicy::Ask => None,
            ToolPolicy::Block => Some(
                "`data_file` is off because `preview_data` is disabled; pass the values as \
                 inline `series`",
            ),
        }
    }

    fn files_allowed(&self) -> bool {
        self.file_refusal().is_none()
    }

    /// The run's built-in entries, the names it must report as disabled, and the prompt
    /// brief — or `None` when no built-in group is on in Settings and in the scope.
    pub fn catalog(&self) -> Option<(Vec<ToolEntry>, Vec<String>, BuiltinBrief)> {
        let settings = self.settings.get();
        let policies = self.mcp.scope_policies(&self.scope);
        let mut entries = Vec::new();
        let mut disabled = Vec::new();
        let mut brief = BuiltinBrief::default();
        if let Some((e, off)) =
            self.group_catalog(Group::Native, &settings, &policies, |t| (t.parameters)())
        {
            brief.native = Some(NativeBrief {
                folders: self
                    .inner
                    .folders
                    .iter()
                    .filter_map(|f| Some((f.alias.clone()?, f.writable)))
                    .collect(),
                tool_count: e.len(),
                search: e.iter().any(|e| e.tool == SEARCH_FILES),
                disabled: off.clone(),
                commands: e
                    .iter()
                    .any(|e| e.tool == RUN_COMMAND)
                    .then(|| self.inner.native.sandbox().enforced()),
                network: None,
            });
            if let Some(brief) = brief.native.as_mut().filter(|b| b.commands == Some(true)) {
                brief.network = self.network_brief(&settings);
            }
            entries.extend(e);
            disabled.extend(off);
        }
        let data_file = self.files_allowed();
        if let Some((e, off)) = self.group_catalog(Group::Artifacts, &settings, &policies, |t| {
            if t.name == SHOW_CHART {
                chart_tool::parameters(data_file)
            } else {
                (t.parameters)()
            }
        }) {
            brief.artifacts = Some(ArtifactsBrief {
                chart: e.iter().any(|e| e.tool == SHOW_CHART),
                data_file,
                canvas: e.iter().any(|e| e.tool == SHOW_CANVAS),
                disabled: off.clone(),
            });
            entries.extend(e);
            disabled.extend(off);
        }
        (brief.native.is_some() || brief.artifacts.is_some()).then_some((entries, disabled, brief))
    }

    /// What confined commands may reach, for the run state. Until a command has needed
    /// the network, nobody knows whether the sandbox can hold one to a proxy, and a run that
    /// may never use it isn't the place to find out: the state then describes the rules a
    /// proxied command gets, and if the check fails, the command's result says it had no
    /// network (`NetworkUse::Unavailable`).
    fn network_brief(&self, settings: &Settings) -> Option<NetworkBrief> {
        let native = &self.inner.native;
        if !native.network_wanted(&settings.native_tools)
            || native.sandbox().network_checked() == Some(false)
        {
            return None;
        }
        self.inner.network.brief(&settings.native_tools)
    }

    /// Runs one call on a blocking thread. Native calls (and charts from a file) hold the
    /// workspace's lifecycle read lock, so chat deletion can't remove it underneath them.
    fn run_blocking(
        &self,
        group: Group,
        tool: String,
        arguments: Value,
        cancel: CancellationToken,
    ) -> ToolFuture {
        let inner = self.inner.clone();
        let host = self.clone();
        let server_id = group.server_id();
        let needs_workspace = match group {
            Group::Native => true,
            Group::Artifacts => chart_file(group, &tool, &arguments).is_some(),
        };
        Box::pin(async move {
            let native = inner.native.clone();
            let chat_id = inner.chat_id;
            // `run_command` drives its process from the blocking worker (which holds the
            // workspace lock) on the run's runtime.
            let runtime = tokio::runtime::Handle::current();
            let workspace_lock = needs_workspace.then(|| native.workspace_lock(chat_id));
            let ran = tokio::task::spawn_blocking(move || -> Result<Ran, String> {
                // The blocking worker re-checks cancellation itself, since the async side
                // may drop this call while it waits for the lock.
                let _read = workspace_lock
                    .as_ref()
                    .map(|l| l.read().expect("workspace lock poisoned"));
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                let roots = if needs_workspace {
                    if group == Group::Artifacts {
                        if let Some(refusal) = host.file_refusal() {
                            return Err(refusal.into());
                        }
                    }
                    Some(
                        inner
                            .roots(&cancel)
                            .map_err(|e| format!("the workspace couldn't be prepared ({e})"))?,
                    )
                } else {
                    None
                };
                // Checked once, as late as possible: Settings and grants are read live.
                if host.policy(server_id, &tool) == ToolPolicy::Block {
                    return Err("this tool is disabled".into());
                }
                match group {
                    Group::Native if tool == RUN_COMMAND => {
                        let roots = roots.expect("native calls have roots");
                        let settings = host.settings.get().native_tools;
                        run_command(&inner, &roots, &arguments, &settings, &cancel, &runtime)
                            .map(Ran::Text)
                    }
                    Group::Native => {
                        let roots = roots.expect("native calls have roots");
                        files::run(&roots, &tool, &arguments, inner.result_cap, &cancel)
                            .map(Ran::Text)
                    }
                    Group::Artifacts if tool == SHOW_CANVAS => show_canvas(&inner, &arguments),
                    Group::Artifacts => {
                        let commands = host.commands_offered();
                        show_chart(&inner, &arguments, roots.as_deref(), commands)
                    }
                }
            })
            .await;
            if needs_workspace {
                native.release_workspace_lock(chat_id);
            }
            match ran {
                Ok(Ok(Ran::Text(text))) => ToolOutput::text(text, false),
                Ok(Ok(Ran::Parts(content))) => ToolOutput {
                    content,
                    is_error: false,
                },
                Ok(Err(e)) => ToolOutput::text(e, true),
                Err(_) => ToolOutput::text("the tool stopped unexpectedly", true),
            }
        })
    }
}

/// Runs one `run_command` call through the sandbox launch path, under `settings` as read at
/// dispatch: the user's opt-in to unsandboxed commands and the network. (The git author is
/// read from the settings file by `command::prepare`, never from this copy.) A
/// confined command gets a proxy of its own when commands may use the network
/// (`NativeTools::commands_network`: this computer's sandbox can hold it to the proxy, on
/// the user's terms; the first one waits for that check, before its time limit starts); the
/// proxy stops with the command.
fn run_command(
    inner: &Inner,
    roots: &Roots,
    arguments: &Value,
    settings: &NativeToolsSettings,
    cancel: &CancellationToken,
    runtime: &tokio::runtime::Handle,
) -> Result<String, String> {
    let req = command::parse(arguments)?;
    // Checked before approval (`refusal`); here for any caller that skips it. A call refused
    // there passes here, as its retry would.
    if let Some(refusal) = inner.alias_refusals.check(&req, &inner.folders) {
        return Err(refusal);
    }
    let data_root = inner.native.data_root().to_path_buf();
    let (launch, mut policy) = command::prepare(roots, &req, data_root)?;
    let mut limits = command::limits(&req, inner.result_cap);
    let sandbox = inner.native.sandbox();
    let wanted = sandbox.enforced() && inner.native.network_wanted(settings);
    let network = wanted && inner.native.commands_network(settings);
    // That can have waited seconds for the check, which goes on for whoever needs it next.
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let gate = network.then(|| inner.network.command_gate()).flatten();
    let local_ports = gate.as_ref().map(|g| g.local_ports()).unwrap_or_default();
    let proxy = match gate {
        Some(gate) => Some(
            runtime
                .block_on(Proxy::start(Arc::new(gate), Arc::new(SystemUpstream)))
                .map_err(|e| format!("the command's network proxy couldn't start ({e})"))?,
        ),
        None => None,
    };
    if let Some(proxy) = &proxy {
        policy.network = proxy.network();
        policy.local_ports = local_ports;
        limits.pause = Some(proxy.pause());
    }
    let allow_unsandboxed = settings.allow_unsandboxed_commands;
    let ran = runtime.block_on(sandbox.run(launch, &policy, allow_unsandboxed, limits, cancel));
    let report = proxy.map(|p| runtime.block_on(p.stop()));
    // The model is never told where the workspace and granted folders are on disk.
    let scrub = inner.scrub(roots);
    let mut ran = ran.map_err(|e| scrub.apply(&e))?;
    if ran.enforced {
        let python = || sandbox.python(Some(&policy));
        let note = command::python_version_note(&ran.outcome.output, python);
        ran.outcome.notes.extend(note);
    }
    let network = match &report {
        Some(report) => NetworkUse::Proxied(report),
        None if wanted && !network => NetworkUse::Unavailable,
        None => NetworkUse::Off,
    };
    command::format(&ran, req.timeout, network, &scrub)
}

/// Validates and stores a chart; the result is the summary for the model plus the part
/// the UI renders it from. `commands` says whether `run_command` is offered to the run.
fn show_chart(
    inner: &Inner,
    arguments: &Value,
    roots: Option<&Roots>,
    commands: bool,
) -> Result<Ran, String> {
    let spec = chart_tool::build(arguments, roots, commands)?;
    let summary = artifacts::chart::summary(&spec);
    store_artifact(inner, ArtifactPayload::Chart(spec), summary)
}

/// Validates and stores a canvas; the result is a short summary (never the html) plus the
/// part the UI shows it from.
fn show_canvas(inner: &Inner, arguments: &Value) -> Result<Ran, String> {
    let spec = canvas::build(arguments)?;
    let summary = canvas::summary(&spec);
    store_artifact(inner, ArtifactPayload::Canvas(spec), summary)
}

fn store_artifact(inner: &Inner, payload: ArtifactPayload, summary: String) -> Result<Ran, String> {
    let chat_id = inner.chat_id;
    let kind = payload.kind();
    let stored = payload.clone();
    let id = inner
        .db
        .call_blocking(move |c| storage::artifacts::insert(c, chat_id, &stored))
        .map_err(|e| format!("the {kind} couldn't be saved ({e})"))?;
    Ok(Ran::Parts(json!([
        { "type": "text", "text": summary },
        artifacts::artifact_part(id, &payload),
    ])))
}

/// The `data_file` of a `show_chart` call, whatever its type: a call that names one needs the
/// workspace and `preview_data`'s permission.
fn chart_file<'a>(group: Group, tool: &str, arguments: &'a Value) -> Option<&'a Value> {
    (group == Group::Artifacts && tool == SHOW_CHART)
        .then(|| arguments.get("data_file").filter(|v| !v.is_null()))
        .flatten()
}

impl ToolHost for BuiltinHost {
    fn policy(&self, server_id: &str, tool: &str) -> ToolPolicy {
        let Some(group) = Group::of(server_id) else {
            return ToolPolicy::Block;
        };
        let settings = self.settings.get();
        let (enabled, global) = group.global(&settings, tool);
        if !enabled || group.def(tool).is_none() || !self.available(group, &settings, tool) {
            return ToolPolicy::Block;
        }
        if group == Group::Native && !self.inner.native_ready {
            return ToolPolicy::Block;
        }
        self.mcp
            .scope_policies(&self.scope)
            .resolve(server_id, tool, global)
            .map_or(ToolPolicy::Block, |r| r.policy)
    }

    /// A chart from a file is also the read `preview_data` does: the stricter of the two
    /// policies holds, and only the tools that ask are changed by "always allow" (#77).
    fn policy_for_call(&self, server_id: &str, tool: &str, arguments: &Value) -> CallPolicy {
        let mut call = CallPolicy::of_tool(server_id, tool, self.policy(server_id, tool));
        let file = Group::of(server_id).and_then(|g| chart_file(g, tool, arguments));
        let (Some(file), true) = (file, call.policy != ToolPolicy::Block) else {
            return call;
        };
        if let Some(refusal) = self.file_refusal() {
            call.policy = ToolPolicy::Block;
            call.blocked = Some(refusal.into());
            return call;
        }
        if self.policy(NATIVE_SERVER_ID, PREVIEW_DATA) == ToolPolicy::Ask {
            call.policy = ToolPolicy::Ask;
            call.asking
                .push((NATIVE_SERVER_ID.into(), PREVIEW_DATA.into()));
        }
        call.reads = Some(
            file.as_str()
                .map_or_else(|| file.to_string(), str::to_owned),
        );
        call
    }

    fn set_policy(&self, server_id: &str, tool: &str, policy: ToolPolicy) {
        self.mcp.grant(&self.scope, server_id, tool, policy);
    }

    /// A `run_command` call that can't work as written, before anyone is asked to approve
    /// it: invalid arguments, or a granted folder's `@name` in the command text (#247).
    fn refusal(&self, server_id: &str, tool: &str, arguments: &Value) -> Option<String> {
        if Group::of(server_id) != Some(Group::Native) || tool != RUN_COMMAND {
            return None;
        }
        match command::parse(arguments) {
            Ok(req) => self.inner.alias_refusals.check(&req, &self.inner.folders),
            Err(e) => Some(e),
        }
    }

    fn call(
        &self,
        server_id: &str,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> ToolFuture {
        match Group::of(server_id) {
            Some(group) => self.run_blocking(group, tool.to_owned(), arguments, cancel),
            None => Box::pin(async { ToolOutput::text("unknown built-in tool", true) }),
        }
    }
}

/// The built-in groups as seen from `scope` (Tools menu, agent editor), each in the shape
/// of an MCP server's view. A group off in Settings, a tool disabled there, or
/// `run_command` while commands aren't allowed, is a ceiling.
pub fn scoped_views(
    native: &NativeTools,
    mcp: &McpManager,
    scope: &PermissionScope,
    settings: &SettingsStore,
) -> Vec<ScopedServerView> {
    let settings = settings.get();
    let commands = native.commands_allowed(&settings.native_tools);
    [Group::Native, Group::Artifacts]
        .into_iter()
        .map(|g| group_view(g, mcp, scope, &settings, commands))
        .collect()
}

fn group_view(
    group: Group,
    mcp: &McpManager,
    scope: &PermissionScope,
    settings: &Settings,
    commands: bool,
) -> ScopedServerView {
    let id = group.server_id();
    let policies = mcp.scope_policies(scope);
    ScopedServerView {
        server_id: id.into(),
        in_scope: policies.allows_server(id),
        default_policy: match &policies {
            ScopePolicies::Agent(servers) => servers
                .iter()
                .find(|s| s.server_id == id)
                .and_then(|s| s.default_policy),
            _ => None,
        },
        tools: group
            .tools()
            .iter()
            .map(|t| {
                let (enabled, global) = group.global(settings, t.name);
                let enabled = enabled && (commands || t.name != RUN_COMMAND);
                let r = policies.policy_for(id, t.name, global);
                ScopedToolView {
                    name: t.name.into(),
                    in_scope: policies.allows_tool(id, t.name),
                    policy: r.policy,
                    overridden: r.overridden,
                    ceiling: !enabled || r.ceiling,
                    changed: false,
                }
            })
            .collect(),
    }
}
