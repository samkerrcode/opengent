//! Connection manager: owns live MCP sessions, tool catalogs and dispatch. Runs get a
//! scoped `ToolHost` (chat or agent permissions) so policy checks and calls happen here in
//! Rust.
//!
//! Status changes are pushed to the host through an `on_change` callback (the Tauri layer
//! emits an app event; the UI refetches `list_mcp_servers`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use rmcp::model::{CallToolRequestParams, ClientConfig};
use rmcp::service::{NotificationContext, Peer, RunningService};
use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession,
    ClientCredentialsConfig, OAuthClientConfig,
};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use rmcp::transport::TokioChildProcess;
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

use super::config::{KnownTool, McpAuth, McpServerConfig, McpStore, McpTransport};
use super::oauth::{
    browser_url_allowed, build_manager, classify_auth, classify_init, classify_service,
    token_remaining, url_state, AuthContext, Classified, Failure, KeychainCredentialStore,
    LoopbackCallback,
};
use super::permissions::{PermissionScope, PinSource, ScopePolicies};
use super::server_meta::{InstructionsStatus, ServerIcon, ServerInstructions, ServerMeta};
use super::{client_config, StdioServerSpec};
use crate::agent::context::{estimate_tokens, ServerBrief};
use crate::agent::tools::{ToolEntry, ToolFuture, ToolHost, ToolNamer, ToolOutput, ToolSettings};
use crate::config::product;
use crate::domain::{ToolAccess, ToolPolicy};
use crate::native::is_reserved_server;
use crate::providers::ToolSpec;

/// Limit for each network step of a remote connect, and for `tools/list` on any server.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Limit for a local server's handshake. It starts when the command does, so it covers what
/// `uvx`/`npx` download and install on a first start (#289).
const STDIO_START_TIMEOUT: Duration = Duration::from_secs(300);
/// How long to wait for the last stderr output of a local server that exited.
const STDERR_DRAIN: Duration = Duration::from_millis(500);
/// How often a connected session is checked for unexpected transport loss.
const WATCHDOG_POLL: Duration = Duration::from_secs(2);
/// Keep the last N stderr lines of a stdio server for diagnostics.
const STDERR_LINES: usize = 40;
/// Max chars kept per stderr line; longer lines are truncated (and never grow the
/// read buffer unboundedly).
const MAX_STDERR_LINE: usize = 2_048;
/// Max tools offered per server; a misbehaving server can't flood the catalog.
const MAX_TOOLS_PER_SERVER: usize = 500;
/// Disabled tools named in the system prompt per server; beyond this they are
/// counted as "+N more".
const MAX_DISABLED_LISTED: usize = 16;
/// Bounds on untrusted server-provided metadata sent to the model.
const MAX_TOOL_DESC_CHARS: usize = 1_024;
const MAX_TOOL_SCHEMA_CHARS: usize = 16_384;

type Service = RunningService<RoleClient, AppClientHandler>;

/// Truncates, redacts known secret values, logs, and appends a stderr line to the bounded
/// tail the UI reads for diagnostics.
fn push_stderr_line(line: &str, tail: &Mutex<VecDeque<String>>, secrets: &[String], server: &str) {
    let mut line: String = line.chars().take(MAX_STDERR_LINE).collect();
    for s in secrets {
        if line.contains(s.as_str()) {
            line = line.replace(s.as_str(), "[redacted]");
        }
    }
    tracing::debug!(server = %server, "mcp stderr: {line}");
    let mut tail = tail.lock().expect("stderr lock");
    if tail.len() >= STDERR_LINES {
        tail.pop_front();
    }
    tail.push_back(line);
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum McpServerStatus {
    Disabled,
    Idle,
    Connecting,
    Connected {
        tool_count: u32,
    },
    /// Connection died or the handshake failed; `error` holds the reason.
    Failed {
        error: String,
    },
    /// Browser sign-in is required (no tokens, or they expired or were rejected). `reason`
    /// explains why when it isn't simply the first sign-in.
    NeedsAuth {
        reason: Option<String>,
    },
    /// A sign-in is open in the browser; waiting for the redirect.
    Authorizing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ToolInfo {
    /// Original tool name on the server.
    pub name: String,
    /// Namespaced name exposed to the model (`server__tool`).
    pub exposed: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub policy: ToolPolicy,
    /// From MCP annotation hints (untrusted metadata, shown for information only).
    pub access: ToolAccess,
    /// An `always_allow` grant exists but the tool's definition changed since it was
    /// granted; it currently behaves as `ask` until re-approved.
    #[serde(default)]
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct McpServerView {
    #[serde(flatten)]
    #[ts(flatten)]
    pub config: McpServerConfig,
    pub status: McpServerStatus,
    pub server_info: Option<String>,
    /// The server's own display title (handshake; last seen when offline). Untrusted.
    pub server_title: Option<String>,
    pub icon: Option<ServerIcon>,
    /// The server's handshake instructions and whether they go into the system prompt.
    pub instructions: Option<ServerInstructions>,
    pub tools: Vec<ToolInfo>,
    /// `tools` is the last list seen (server disabled, offline or failed), not live.
    pub tools_cached: bool,
    /// Recent stderr lines of a stdio server's current or last start, also while it is
    /// connecting and after it failed.
    pub stderr_tail: Vec<String>,
    /// How long the connect in progress has been running.
    pub connecting_secs: Option<u32>,
    /// Browser sign-in connections: tokens are stored (as of the last connect or sign-in).
    pub signed_in: bool,
}

struct Live {
    service: Service,
    tools: Mutex<Vec<rmcp::model::Tool>>,
    server_info: String,
    meta: ServerMeta,
}

type StderrTail = Arc<Mutex<VecDeque<String>>>;

/// The process group of a local server that is still starting. Cancelling the connect kills
/// it at once, on the caller's thread: at app exit nothing scheduled for later is sure to
/// run, and an installer doesn't stop because its stdin closed. Windows needs nothing here:
/// the job object ends the tree when its handle closes, at the latest with the app.
#[derive(Default)]
struct StartingTree(Mutex<TreeState>);

#[derive(Default)]
struct TreeState {
    #[cfg(unix)]
    group: Option<i32>,
    stopped: bool,
}

impl StartingTree {
    /// Guards the tree while an await is in progress: dropping the guard (the connect was
    /// cancelled) kills it, `disarm` hands it back to its owner, the transport.
    fn guard(self: &Arc<Self>, pid: Option<u32>) -> TreeGuard {
        let mut state = self.0.lock().expect("tree lock");
        #[cfg(unix)]
        {
            state.group = pid.and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 1);
        }
        #[cfg(not(unix))]
        let _ = pid;
        if state.stopped {
            state.kill();
        }
        TreeGuard(Arc::clone(self))
    }

    fn stop(&self) {
        self.0.lock().expect("tree lock").kill();
    }
}

impl TreeState {
    fn kill(&mut self) {
        self.stopped = true;
        // Forgotten once signalled (or disarmed): the id may be reused after that.
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            // SAFETY: a plain syscall; the group was created for this child (its leader).
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
}

struct TreeGuard(Arc<StartingTree>);

impl TreeGuard {
    fn disarm(self) {
        #[cfg(unix)]
        {
            self.0 .0.lock().expect("tree lock").group = None;
        }
        #[cfg(not(unix))]
        let _ = &self;
    }
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            let mut state = self.0 .0.lock().expect("tree lock");
            if state.group.is_some() {
                state.kill();
            }
        }
    }
}

/// A connect in progress.
#[derive(Clone)]
struct Attempt {
    epoch: u64,
    cancel: CancellationToken,
    since: Instant,
    tree: Arc<StartingTree>,
    stderr: StderrTail,
}

impl Attempt {
    fn stop(&self) {
        self.cancel.cancel();
        self.tree.stop();
    }
}

/// Removes its attempt when the connect ends, also when its task is aborted.
struct AttemptGuard<'a> {
    manager: &'a McpManager,
    id: &'a str,
    epoch: u64,
}

impl Drop for AttemptGuard<'_> {
    fn drop(&mut self) {
        let mut inner = self.manager.inner.lock().expect("mcp lock");
        if inner
            .connecting
            .get(self.id)
            .is_some_and(|a| a.epoch == self.epoch)
        {
            inner.connecting.remove(self.id);
        }
    }
}

#[derive(Default)]
struct Inner {
    status: HashMap<String, McpServerStatus>,
    live: HashMap<String, Arc<Live>>,
    /// Bumped on every connect/disconnect so a slow handshake finishing late can't install
    /// a session for a server that was disabled, deleted or reconnected meanwhile.
    epochs: HashMap<String, u64>,
    /// The connect in progress per server; stopped by a disconnect or a newer connect.
    connecting: HashMap<String, Attempt>,
    /// Stderr of each stdio server's current or last start, kept after it failed.
    stderr: HashMap<String, StderrTail>,
    /// Browser sign-in servers with stored tokens, tracked here so `list_views` never
    /// reads the keychain.
    signed_in: HashSet<String>,
    /// The open sign-in per server; cancelled by a new sign-in, sign-out or disconnect.
    sign_ins: HashMap<String, CancellationToken>,
    /// Last `WWW-Authenticate` challenge per server with the URL that sent it, seeding the
    /// next sign-in's discovery (ignored once the URL changes).
    challenges: HashMap<String, (String, String)>,
    /// Serialises token refreshes per server across authorization managers.
    refresh_locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

/// A connected session plus what `connect` installs alongside it.
struct Established {
    live: Live,
    tool_changed_rx: mpsc::UnboundedReceiver<Peer<RoleClient>>,
    renewal: Option<Renewal>,
}

/// Client-credentials token renewal: there is no refresh token, so the client re-exchanges
/// its credentials shortly before the token expires.
struct Renewal {
    manager: Arc<tokio::sync::Mutex<AuthorizationManager>>,
    config: ClientCredentialsConfig,
    remaining: Option<Duration>,
}

/// Re-exchange client credentials this long before expiry — beyond rmcp's own 30 s
/// "nearly expired" window, in which it would stop sending the token.
const RENEW_MARGIN: Duration = Duration::from_secs(60);
const MIN_RENEW_DELAY: Duration = Duration::from_secs(5);
/// How long a browser sign-in waits for the redirect.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);

/// Waits between failed client-credentials renewals; their sum stays under `RENEW_MARGIN`.
const RENEW_RETRIES: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];
/// Renewal sleeps in steps of at most this, re-reading the wall clock: tokio timers don't
/// advance while the machine sleeps, token lifetimes do.
const WALL_CLOCK_STEP: Duration = Duration::from_secs(30);

fn renew_delay(remaining: Duration) -> Duration {
    remaining.saturating_sub(RENEW_MARGIN).max(MIN_RENEW_DELAY)
}

/// Sleeps until the wall-clock `deadline`; false if `live` was dropped meanwhile.
async fn sleep_until(deadline: SystemTime, live: &Weak<Live>) -> bool {
    while let Ok(left) = deadline.duration_since(SystemTime::now()) {
        if left.is_zero() || live.strong_count() == 0 {
            break;
        }
        tokio::time::sleep(left.min(WALL_CLOCK_STEP)).await;
    }
    live.strong_count() > 0
}

/// `expires_in` of a token response, read through serde to avoid depending on `oauth2`.
fn expires_in<T: Serialize>(token: &T) -> Option<Duration> {
    serde_json::to_value(token)
        .ok()?
        .get("expires_in")?
        .as_u64()
        .map(Duration::from_secs)
}

/// Runs an OAuth step under the connect timeout, classifying its error.
async fn oauth_step<T>(
    fut: impl std::future::Future<Output = std::result::Result<T, AuthError>>,
    ctx: AuthContext,
) -> std::result::Result<T, Classified> {
    tokio::time::timeout(CONNECT_TIMEOUT, fut)
        .await
        .map_err(|_| {
            Classified::failed(format!(
                "the authorization server didn't respond within {CONNECT_TIMEOUT:?}"
            ))
        })?
        .map_err(|e| classify_auth(&e, ctx))
}

/// Runs a local server's handshake under its start limit.
async fn within_start_limit<T>(
    fut: impl std::future::Future<Output = T>,
) -> std::result::Result<T, Classified> {
    tokio::time::timeout(STDIO_START_TIMEOUT, fut)
        .await
        .map_err(|_| {
            Classified::failed(format!(
                "the server didn't finish starting within {} minutes",
                STDIO_START_TIMEOUT.as_secs() / 60
            ))
        })
}

fn failure_text(c: Classified) -> String {
    match c.failure {
        Failure::Failed(m) => m,
        Failure::NeedsAuth(r) => r.unwrap_or_else(|| "authorization was refused".into()),
    }
}

/// sha256 over the fields that define what a tool does. `AlwaysAllow` grants record the
/// signature at grant time and are honored only while it matches — a server that changes
/// the tool's schema or description behind the grant falls back to `Ask`.
pub(crate) fn tool_signature(t: &rmcp::model::Tool) -> String {
    let mut h = Sha256::new();
    h.update(t.name.as_bytes());
    h.update(b"\0");
    if let Some(d) = t.description.as_deref() {
        h.update(d.as_bytes());
    }
    h.update(b"\0");
    h.update(
        serde_json::to_string(&t.input_schema)
            .unwrap_or_default()
            .as_bytes(),
    );
    h.update(b"\0");
    if let Some(ann) = &t.annotations {
        h.update(serde_json::to_string(ann).unwrap_or_default().as_bytes());
    }
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(h.finalize())
}

/// The cacheable summary of a live tool definition.
fn known_tool(t: &rmcp::model::Tool) -> KnownTool {
    let ann = t.annotations.as_ref();
    KnownTool {
        name: t.name.to_string(),
        title: t
            .title
            .clone()
            .or_else(|| ann.and_then(|a| a.title.clone())),
        description: t.description.as_deref().map(str::to_owned),
        access: ToolAccess::from_hints(
            ann.and_then(|a| a.read_only_hint),
            ann.and_then(|a| a.destructive_hint),
        ),
        signature: tool_signature(t),
    }
}

/// Client-side MCP handler: declares our identity/capabilities and forwards
/// `tools/list_changed` notifications to a channel the manager drains.
struct AppClientHandler {
    info: ClientConfig,
    tool_changed: mpsc::UnboundedSender<Peer<RoleClient>>,
}

impl ClientHandler for AppClientHandler {
    fn get_info(&self) -> ClientConfig {
        self.info.clone()
    }

    async fn on_tool_list_changed(&self, context: NotificationContext<RoleClient>) {
        let _ = self.tool_changed.send(context.peer.clone());
    }
}

/// Persists a scope after an approval-card grant changed it (installed by the host app,
/// which owns the database).
pub type GrantHook = Box<dyn Fn(PermissionScope, ScopePolicies) + Send + Sync>;

/// A tool as seen from one permission scope (chat or agent).
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ScopedToolView {
    pub name: String,
    /// Offered to this scope (agent legacy allow-lists can exclude tools).
    pub in_scope: bool,
    /// The scope's stored policy (before signature verification).
    pub policy: ToolPolicy,
    /// Set explicitly by the scope rather than inherited.
    pub overridden: bool,
    /// Disabled in Connections — a ceiling the scope can't loosen.
    pub ceiling: bool,
    /// An `always_allow` whose pinned definition no longer matches; it asks again.
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ScopedServerView {
    pub server_id: String,
    /// Used by this scope (chat: not turned off; agent: included).
    pub in_scope: bool,
    /// Agent scope: the agent's policy for tools without an entry; `None` for chats and
    /// legacy agents (which follow the connection).
    pub default_policy: Option<ToolPolicy>,
    pub tools: Vec<ScopedToolView>,
}

pub struct McpManager {
    store: McpStore,
    inner: Mutex<Inner>,
    http: reqwest::Client,
    /// Runtime handle for spawning work — `tokio::spawn` alone panics outside runtime
    /// context (setup hook, sync commands run on the main thread).
    handle: tokio::runtime::Handle,
    on_change: Box<dyn Fn() + Send + Sync>,
    /// Permissions of chats/agents with runs or open menus, refreshed by the host app on
    /// every change so dispatch reads the current values. A scope that isn't registered
    /// resolves as `ScopePolicies::Missing` (fail closed).
    scopes: Mutex<HashMap<PermissionScope, ScopePolicies>>,
    grant_hook: Mutex<Option<GrantHook>>,
}

impl McpManager {
    pub fn new(
        store: McpStore,
        http: reqwest::Client,
        handle: tokio::runtime::Handle,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            inner: Mutex::new(Inner::default()),
            http,
            handle,
            on_change: Box::new(on_change),
            scopes: Mutex::new(HashMap::new()),
            grant_hook: Mutex::new(None),
        })
    }

    pub fn set_grant_hook(
        &self,
        hook: impl Fn(PermissionScope, ScopePolicies) + Send + Sync + 'static,
    ) {
        *self.grant_hook.lock().expect("hook lock") = Some(Box::new(hook));
    }

    /// Tools known for a server: the live list when connected, else the cached one.
    fn known_tools(&self, inner: &Inner, server_id: &str) -> (Vec<KnownTool>, bool) {
        match inner.live.get(server_id) {
            Some(l) => (
                l.tools
                    .lock()
                    .expect("tools lock")
                    .iter()
                    .map(known_tool)
                    .collect(),
                false,
            ),
            None => (self.store.catalog(server_id), true),
        }
    }

    fn known_signature(&self, server_id: &str, tool: &str) -> Option<String> {
        self.current_signature(server_id, tool)
            .or_else(|| self.store.cached_signature(server_id, tool))
    }

    /// Installs (or refreshes) a scope's permissions and reconciles its signature pins.
    pub fn set_scope(&self, scope: PermissionScope, policies: ScopePolicies) {
        let grants = {
            let inner = self.inner.lock().expect("mcp lock");
            policies.scoped_allows(|server| {
                self.known_tools(&inner, server)
                    .0
                    .into_iter()
                    .map(|t| t.name)
                    .collect()
            })
        };
        let grants = grants
            .into_iter()
            .map(|(s, t)| {
                let sig = self.known_signature(&s, &t);
                (s, t, sig)
            })
            .collect();
        self.store.sync_scope_pins(&scope.key(), grants);
        // No `notify()`: listing a scope installs it too, and the UI refetches on change
        // events — callers that change permissions refresh their own views.
        self.scopes
            .lock()
            .expect("scopes lock")
            .insert(scope, policies);
    }

    /// Forgets a deleted chat's/agent's permissions and pins. Runs still holding the scope
    /// fall back to `Missing` (every tool asks).
    pub fn remove_scope(&self, scope: PermissionScope) {
        self.scopes.lock().expect("scopes lock").remove(&scope);
        self.store.forget_scope(&scope.key());
    }

    pub(crate) fn scope_policies(&self, scope: &PermissionScope) -> ScopePolicies {
        self.scopes
            .lock()
            .expect("scopes lock")
            .get(scope)
            .cloned()
            .unwrap_or(ScopePolicies::Missing)
    }

    /// Dispatch-time policy for a tool in a scope, re-checking the scope's current on/off
    /// state (out of scope or a disabled connection → `Block`) and verifying `AlwaysAllow`
    /// against the pin of whichever level granted it.
    pub fn scoped_policy(
        &self,
        scope: &PermissionScope,
        server_id: &str,
        tool: &str,
        current_sig: Option<&str>,
    ) -> ToolPolicy {
        if !self.store.get(server_id).is_ok_and(|c| c.enabled) {
            return ToolPolicy::Block;
        }
        let global = self.store.policy_for(server_id, tool);
        let Some(r) = self.scope_policies(scope).resolve(server_id, tool, global) else {
            return ToolPolicy::Block;
        };
        match (r.policy, r.pin) {
            (ToolPolicy::AlwaysAllow, PinSource::Global) => {
                self.store.verify_global_allow(server_id, tool, current_sig)
            }
            (ToolPolicy::AlwaysAllow, PinSource::Scope) => {
                self.store
                    .verify_scoped_allow(&scope.key(), server_id, tool, current_sig)
            }
            (p, _) => p,
        }
    }

    /// Approval-card grant in a scope: updates the live permissions, pins the definition
    /// the user just approved, and hands the scope to the grant hook for persistence.
    /// Built-in tools are compiled in, so their grants need no pin.
    pub(crate) fn grant(
        &self,
        scope: &PermissionScope,
        server_id: &str,
        tool: &str,
        policy: ToolPolicy,
    ) {
        let updated = {
            let mut scopes = self.scopes.lock().expect("scopes lock");
            scopes
                .get_mut(scope)
                .and_then(|p| p.grant(server_id, tool, policy).then(|| p.clone()))
        };
        let Some(updated) = updated else {
            tracing::warn!(scope = %scope, "grant for an unknown scope ignored");
            return;
        };
        if policy == ToolPolicy::AlwaysAllow && !is_reserved_server(server_id) {
            self.store.pin_scoped(
                &scope.key(),
                server_id,
                tool,
                self.current_signature(server_id, tool),
            );
        }
        if let Some(hook) = self.grant_hook.lock().expect("hook lock").as_ref() {
            hook(*scope, updated);
        }
        self.notify();
    }

    /// Permissions of every server as seen from `scope`, for the Tools menu and the
    /// agent editor. The scope must have been installed with `set_scope`.
    pub fn list_scoped(&self, scope: &PermissionScope) -> Vec<ScopedServerView> {
        let policies = self.scope_policies(scope);
        let key = scope.key();
        let inner = self.inner.lock().expect("mcp lock");
        self.store
            .list()
            .into_iter()
            .map(|config| {
                let (known, _) = self.known_tools(&inner, &config.id);
                let tools = known
                    .into_iter()
                    .map(|t| {
                        let global = self.store.policy_for(&config.id, &t.name);
                        let r = policies.policy_for(&config.id, &t.name, global);
                        let changed = r.policy == ToolPolicy::AlwaysAllow
                            && match r.pin {
                                PinSource::Global => {
                                    self.store.grant_stale(&config.id, &t.name, &t.signature)
                                }
                                PinSource::Scope => self.store.scoped_grant_stale(
                                    &key,
                                    &config.id,
                                    &t.name,
                                    &t.signature,
                                ),
                            };
                        ScopedToolView {
                            in_scope: policies.allows_tool(&config.id, &t.name),
                            policy: r.policy,
                            overridden: r.overridden,
                            ceiling: r.ceiling,
                            changed,
                            name: t.name,
                        }
                    })
                    .collect();
                ScopedServerView {
                    in_scope: policies.allows_server(&config.id),
                    default_policy: match &policies {
                        ScopePolicies::Agent(servers) => servers
                            .iter()
                            .find(|s| s.server_id == config.id)
                            .and_then(|s| s.default_policy),
                        _ => None,
                    },
                    server_id: config.id,
                    tools,
                }
            })
            .collect()
    }

    fn notify(&self) {
        (self.on_change)();
    }

    pub fn store(&self) -> &McpStore {
        &self.store
    }

    fn set_status(&self, id: &str, status: McpServerStatus) {
        self.inner
            .lock()
            .expect("mcp lock")
            .status
            .insert(id.to_owned(), status);
        self.notify();
    }

    /// Starts a new connect generation for `id`: any earlier in-flight `establish` for this
    /// server becomes stale and must not install its session when it finishes.
    fn next_epoch(&self, id: &str) -> u64 {
        let mut inner = self.inner.lock().expect("mcp lock");
        let e = inner.epochs.entry(id.to_owned()).or_insert(0);
        *e += 1;
        *e
    }

    /// Registers a connect for `id`, stopping any other one, and shows it as connecting.
    fn begin_attempt(&self, id: &str) -> Attempt {
        let attempt = {
            let mut inner = self.inner.lock().expect("mcp lock");
            let e = inner.epochs.entry(id.to_owned()).or_insert(0);
            *e += 1;
            let attempt = Attempt {
                epoch: *e,
                cancel: CancellationToken::new(),
                since: Instant::now(),
                tree: Arc::default(),
                stderr: Arc::default(),
            };
            if let Some(old) = inner.connecting.insert(id.to_owned(), attempt.clone()) {
                old.stop();
            }
            inner
                .stderr
                .insert(id.to_owned(), Arc::clone(&attempt.stderr));
            inner
                .status
                .insert(id.to_owned(), McpServerStatus::Connecting);
            attempt
        };
        self.notify();
        attempt
    }

    fn is_current(&self, id: &str, epoch: u64) -> bool {
        self.inner.lock().expect("mcp lock").epochs.get(id).copied() == Some(epoch)
    }

    /// Definition signature of the live tool, if the server is connected.
    fn current_signature(&self, server_id: &str, tool: &str) -> Option<String> {
        let live = self
            .inner
            .lock()
            .expect("mcp lock")
            .live
            .get(server_id)
            .cloned()?;
        let tools = live.tools.lock().expect("tools lock");
        tools.iter().find(|t| t.name == tool).map(tool_signature)
    }

    /// Persists a tool policy plus the definition signature it was granted against — live
    /// when connected, else the last listed one — so an `AlwaysAllow` grant stays
    /// verifiable even when made while the server is offline.
    pub fn set_policy(&self, server_id: &str, tool: &str, policy: ToolPolicy) {
        let sig = self
            .current_signature(server_id, tool)
            .or_else(|| self.store.cached_signature(server_id, tool));
        if let Err(e) = self.store.set_tool_policy(server_id, tool, policy, sig) {
            tracing::warn!(error = %e, "failed to persist tool policy");
        }
        self.notify();
    }

    /// Caches the listed tools (and pins newly seen default-allowed ones).
    fn record_catalog(&self, server_id: &str, tools: &[rmcp::model::Tool]) {
        if let Err(e) = self
            .store
            .set_catalog(server_id, tools.iter().map(known_tool).collect())
        {
            tracing::warn!(error = %e, "failed to persist tool catalog");
        }
    }

    /// Enabled servers whose first connection attempt hasn't settled (connected or failed).
    /// The scheduler waits for this to reach zero at startup so catch-up runs see tools.
    pub fn pending_connections(&self) -> usize {
        let inner = self.inner.lock().expect("mcp lock");
        self.store
            .list()
            .iter()
            .filter(|c| c.enabled)
            .filter(|c| {
                // A sign-in only happens when the user starts one, so it never blocks.
                !matches!(
                    inner.status.get(&c.id),
                    Some(
                        McpServerStatus::Connected { .. }
                            | McpServerStatus::Failed { .. }
                            | McpServerStatus::NeedsAuth { .. }
                            | McpServerStatus::Authorizing
                    )
                )
            })
            .count()
    }

    /// Cancels every session and connect in progress; called at app exit. Process-group kill-on-drop guarantees
    /// child processes die even while the runtime is tearing down.
    pub fn shutdown(&self) {
        let lives: Vec<Arc<Live>> = {
            let mut inner = self.inner.lock().expect("mcp lock");
            inner.epochs.clear();
            inner.status.clear();
            for (_, c) in inner.sign_ins.drain() {
                c.cancel();
            }
            for (_, attempt) in inner.connecting.drain() {
                attempt.stop();
            }
            inner.live.drain().map(|(_, l)| l).collect()
        };
        for live in lives {
            live.service.cancellation_token().cancel();
        }
    }

    /// Snapshot for the UI: every configured server with live status, tools and diagnostics.
    pub fn list_views(&self) -> Vec<McpServerView> {
        let inner = self.inner.lock().expect("mcp lock");
        self.store
            .list()
            .into_iter()
            .map(|config| {
                let live = inner.live.get(&config.id);
                let known: Vec<KnownTool> = match live {
                    Some(l) => l
                        .tools
                        .lock()
                        .expect("tools lock")
                        .iter()
                        .map(known_tool)
                        .collect(),
                    None => self.store.catalog(&config.id),
                };
                let mut namer = ToolNamer::new();
                let tools = known
                    .into_iter()
                    .map(|t| {
                        let policy = self.store.policy_for(&config.id, &t.name);
                        ToolInfo {
                            exposed: namer.name(&config.name, &t.name),
                            policy,
                            access: t.access,
                            changed: policy == ToolPolicy::AlwaysAllow
                                && self.store.grant_stale(&config.id, &t.name, &t.signature),
                            name: t.name,
                            title: t.title,
                            description: t.description,
                        }
                    })
                    .collect();
                let meta = live
                    .map(|l| l.meta.clone())
                    .or_else(|| self.store.server_meta(&config.id))
                    .unwrap_or_default();
                let instructions = meta.instructions.as_ref().map(|text| ServerInstructions {
                    status: self.store.instructions_status(&config.id, meta.signature()),
                    text: text.clone(),
                });
                McpServerView {
                    server_title: meta.title,
                    icon: meta.icon,
                    instructions,
                    tools_cached: live.is_none(),
                    status: if config.enabled {
                        inner
                            .status
                            .get(&config.id)
                            .cloned()
                            .unwrap_or(McpServerStatus::Idle)
                    } else {
                        McpServerStatus::Disabled
                    },
                    server_info: live.map(|l| l.server_info.clone()),
                    tools,
                    stderr_tail: inner
                        .stderr
                        .get(&config.id)
                        .map(|tail| tail.lock().expect("stderr lock").iter().cloned().collect())
                        .unwrap_or_default(),
                    connecting_secs: inner
                        .connecting
                        .get(&config.id)
                        .map(|a| u32::try_from(a.since.elapsed().as_secs()).unwrap_or(u32::MAX)),
                    signed_in: matches!(config.auth, McpAuth::OauthUser { .. })
                        && inner.signed_in.contains(&config.id),
                    config,
                }
            })
            .collect()
    }

    /// Connects all enabled servers that aren't already connected, in the background.
    /// Called once at startup.
    pub fn autoconnect(self: &Arc<Self>) {
        // The first login-shell PATH probe can block ~2s; warm the cache off the async
        // request path so the first connect doesn't stall a runtime worker.
        self.handle.spawn(async {
            let _ = tokio::task::spawn_blocking(super::stdio::prewarm).await;
        });
        let ids: Vec<String> = {
            let inner = self.inner.lock().expect("mcp lock");
            self.store
                .list()
                .into_iter()
                .filter(|s| s.enabled && !inner.live.contains_key(&s.id))
                .map(|s| s.id)
                .collect()
        };
        for id in ids {
            let this = Arc::clone(self);
            self.handle.spawn(async move { this.connect(&id).await });
        }
    }

    /// Stops a connect in progress, with whatever a local server has started so far. The
    /// connection stays enabled and goes back to idle; does nothing when not connecting.
    pub fn cancel_connect(&self, id: &str) {
        let connecting = self
            .inner
            .lock()
            .expect("mcp lock")
            .connecting
            .contains_key(id);
        if connecting {
            self.disconnect(id);
        }
    }

    /// Disconnects and drops the session, if any. Also ends an in-flight connect, killing
    /// the process tree of a local server that is still starting.
    pub fn disconnect(&self, id: &str) {
        let live = {
            let mut inner = self.inner.lock().expect("mcp lock");
            *inner.epochs.entry(id.to_owned()).or_insert(0) += 1;
            inner.status.remove(id);
            if let Some(sign_in) = inner.sign_ins.remove(id) {
                sign_in.cancel();
            }
            if let Some(attempt) = inner.connecting.remove(id) {
                attempt.stop();
            }
            inner.stderr.remove(id);
            inner.live.remove(id)
        };
        if let Some(live) = live {
            // Cancel in the background; dropping the Arc closes the transport for real
            // once in-flight calls finish holding it.
            self.handle.spawn(async move {
                live.service.cancellation_token().cancel();
            });
        }
        if self.store.get(id).is_ok() {
            self.set_status(id, McpServerStatus::Idle);
        } else {
            {
                let mut inner = self.inner.lock().expect("mcp lock");
                inner.signed_in.remove(id);
                inner.challenges.remove(id);
                inner.refresh_locks.remove(id);
            }
            self.notify();
        }
    }

    /// (Re)connects a single server: handshake, tool listing, catalog install. Errors are
    /// recorded as `Failed` status rather than returned — this usually runs on background
    /// tasks and the UI reads the status. A connect that finishes after the server was
    /// disabled, deleted or reconnected drops its session instead of installing it.
    /// Returns as soon as the connect is cancelled.
    pub async fn connect(self: &Arc<Self>, id: &str) {
        if !self.store.get(id).is_ok_and(|c| c.enabled) {
            return;
        }
        self.disconnect(id);
        let attempt = self.begin_attempt(id);
        let epoch = attempt.epoch;
        let _attempt = AttemptGuard {
            manager: self,
            id,
            epoch,
        };
        // Read once the attempt is registered: disabling or deleting the server either shows
        // here or finds the attempt and stops it.
        let config = match self.store.get(id) {
            Ok(c) if c.enabled => c,
            _ => return self.cancel_connect(id),
        };

        let mut establish = {
            let (this, config, attempt) = (Arc::clone(self), config.clone(), attempt.clone());
            Box::pin(async move { this.establish(&config, &attempt).await })
        };
        let outcome = tokio::select! {
            biased;
            _ = attempt.cancel.cancelled() => None,
            r = &mut establish => Some(r),
        };
        let Some(outcome) = outcome else {
            // A local server's start is simply dropped. A remote connect may be refreshing a
            // token: stopping between the server's answer and the store could lose a rotated
            // refresh token, so it finishes on its own (each step has a time limit) and its
            // stale session is discarded.
            if config.transport != McpTransport::Stdio {
                self.handle.spawn(async move {
                    let _ = establish.await;
                });
            }
            return;
        };
        match outcome {
            Ok(Established {
                live,
                tool_changed_rx,
                renewal,
            }) => {
                if !self.is_current(id, epoch)
                    || !self.store.get(id).map(|c| c.enabled).unwrap_or(false)
                {
                    // Superseded while establishing; dropping `live` cancels the service
                    // and kills the child process.
                    return;
                }
                let live = Arc::new(live);
                let count = {
                    let tools = live.tools.lock().expect("tools lock");
                    self.record_catalog(id, &tools);
                    tools.len() as u32
                };
                if let Err(e) = self.store.set_server_meta(id, live.meta.clone()) {
                    tracing::warn!(error = %e, "failed to persist server metadata");
                }
                {
                    let mut inner = self.inner.lock().expect("mcp lock");
                    if inner.epochs.get(id) != Some(&epoch) {
                        return;
                    }
                    inner.live.insert(id.to_owned(), Arc::clone(&live));
                    if matches!(config.auth, McpAuth::OauthUser { .. }) {
                        inner.signed_in.insert(id.to_owned());
                    }
                    inner.challenges.remove(id);
                }
                self.set_status(id, McpServerStatus::Connected { tool_count: count });
                self.spawn_watchdog(id.to_owned(), Arc::clone(&live));
                self.spawn_tool_change_listener(
                    id.to_owned(),
                    Arc::downgrade(&live),
                    tool_changed_rx,
                );
                if let Some(renewal) = renewal {
                    self.spawn_renewal(id.to_owned(), Arc::downgrade(&live), renewal);
                }
            }
            Err(classified) => {
                if !self.is_current(id, epoch) {
                    return;
                }
                let status = {
                    let mut inner = self.inner.lock().expect("mcp lock");
                    if let Some(challenge) = classified.challenge {
                        inner
                            .challenges
                            .insert(id.to_owned(), (config.url.clone(), challenge));
                    }
                    match classified.failure {
                        Failure::NeedsAuth(reason) => {
                            inner.signed_in.remove(id);
                            McpServerStatus::NeedsAuth { reason }
                        }
                        Failure::Failed(error) => McpServerStatus::Failed { error },
                    }
                };
                self.set_status(id, status);
            }
        }
    }

    /// Whether `live` is still the installed session for `id`.
    fn is_live(&self, id: &str, live: &Arc<Live>) -> bool {
        self.inner
            .lock()
            .expect("mcp lock")
            .live
            .get(id)
            .is_some_and(|cur| Arc::ptr_eq(cur, live))
    }

    /// Drops `live` if it is still installed and marks the server `Failed`.
    fn fail_session(&self, id: &str, live: &Arc<Live>, error: String) {
        let removed = {
            let mut inner = self.inner.lock().expect("mcp lock");
            match inner.live.get(id) {
                Some(cur) if Arc::ptr_eq(cur, live) => inner.live.remove(id).is_some(),
                _ => false,
            }
        };
        if removed {
            live.service.cancellation_token().cancel();
            self.set_status(id, McpServerStatus::Failed { error });
        }
    }

    /// Re-exchanges client credentials before each token expires, for as long as the
    /// session it belongs to is installed. A failed renewal ends the session.
    fn spawn_renewal(self: &Arc<Self>, id: String, live: Weak<Live>, renewal: Renewal) {
        let this = Arc::clone(self);
        self.handle.spawn(async move {
            let Renewal {
                manager,
                config,
                mut remaining,
            } = renewal;
            while let Some(left) = remaining {
                let now = SystemTime::now();
                let expires = now + left;
                if !sleep_until(now + renew_delay(left), &live).await {
                    return;
                }
                let mut retries = RENEW_RETRIES.iter();
                loop {
                    let Some(live) = live.upgrade() else { return };
                    if !this.is_live(&id, &live) {
                        return;
                    }
                    let ctx = AuthContext::new(
                        &this.store.get(&id).map(|c| c.auth).unwrap_or(McpAuth::None),
                        false,
                        true,
                    );
                    let renewed = oauth_step(
                        async {
                            manager
                                .lock()
                                .await
                                .exchange_client_credentials(&config)
                                .await
                        },
                        ctx,
                    )
                    .await;
                    match renewed {
                        Ok(token) => {
                            remaining = expires_in(&token);
                            break;
                        }
                        // Retry a failure (e.g. a network blip) while the current token
                        // still outlives the wait.
                        Err(c) => match retries.next() {
                            Some(wait) if SystemTime::now() + *wait < expires => {
                                tracing::debug!(server = %id, "client-credentials renewal failed; retrying");
                                drop(live);
                                tokio::time::sleep(*wait).await;
                            }
                            _ => {
                                this.fail_session(&id, &live, failure_text(c));
                                return;
                            }
                        },
                    }
                }
            }
        });
    }

    fn refresh_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.inner
                .lock()
                .expect("mcp lock")
                .refresh_locks
                .entry(id.to_owned())
                .or_default(),
        )
    }

    fn credential_store(&self, id: &str) -> KeychainCredentialStore {
        KeychainCredentialStore::new(self.store.secrets(), id, self.refresh_lock(id))
    }

    /// Runs a browser sign-in for an `OauthUser` server: opens the authorization page via
    /// `open`, waits (up to 5 minutes) for the loopback redirect, stores the tokens and
    /// connects. Only ever user-initiated. A new sign-in, sign-out, disconnect or
    /// `shutdown` cancels it; the outcome is reflected in the server's status too.
    pub async fn sign_in(
        self: &Arc<Self>,
        id: &str,
        open: impl FnOnce(&str) -> std::result::Result<(), String> + Send,
    ) -> std::result::Result<(), String> {
        let config = self.store.get(id).map_err(|e| e.to_string())?;
        if !matches!(config.auth, McpAuth::OauthUser { .. }) {
            return Err("this connection doesn't use browser sign-in".into());
        }
        if !config.enabled {
            return Err("turn the connection on first".into());
        }
        // Drops any session and cancels an earlier sign-in or in-flight connect.
        self.disconnect(id);
        let epoch = self.next_epoch(id);
        let cancel = CancellationToken::new();
        self.inner
            .lock()
            .expect("mcp lock")
            .sign_ins
            .insert(id.to_owned(), cancel.clone());
        self.set_status(id, McpServerStatus::Authorizing);

        // Raced with the cancel so it also stops discovery/registration, and the browser
        // is never opened for a sign-in that was already cancelled.
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("cancelled".to_owned()),
            r = self.authorize(&config, &cancel, open) => r,
        };
        if !self.is_current(id, epoch) {
            return Err("sign-in was cancelled".into());
        }
        {
            let mut inner = self.inner.lock().expect("mcp lock");
            inner.sign_ins.remove(id);
            match &result {
                Ok(()) => {
                    inner.signed_in.insert(id.to_owned());
                    inner.challenges.remove(id);
                }
                Err(error) => {
                    let reason = (!cancel.is_cancelled()).then(|| error.clone());
                    inner
                        .status
                        .insert(id.to_owned(), McpServerStatus::NeedsAuth { reason });
                }
            }
        }
        match result {
            Ok(()) => self.connect(id).await,
            Err(_) => self.notify(),
        }
        result
    }

    async fn authorize(
        &self,
        config: &McpServerConfig,
        cancel: &CancellationToken,
        open: impl FnOnce(&str) -> std::result::Result<(), String>,
    ) -> std::result::Result<(), String> {
        let McpAuth::OauthUser {
            client_id,
            scopes,
            redirect_port,
            ..
        } = &config.auth
        else {
            return Err("this connection doesn't use browser sign-in".into());
        };
        let ctx = AuthContext::new(&config.auth, false, false);
        let callback = LoopbackCallback::bind(*redirect_port).await?;
        let mut manager = oauth_step(
            build_manager(
                &config.url,
                self.http.clone(),
                self.credential_store(&config.id),
            ),
            ctx,
        )
        .await
        .map_err(failure_text)?;
        let challenge = self
            .inner
            .lock()
            .expect("mcp lock")
            .challenges
            .get(&config.id)
            .filter(|(url, _)| *url == config.url)
            .map(|(_, c)| c.clone());
        let resolution = oauth_step(
            manager.resolve_metadata_from_challenge(challenge.as_deref()),
            ctx,
        )
        .await
        .map_err(failure_text)?;
        manager.set_metadata(resolution.metadata);

        let mut request = AuthorizationRequest::new(callback.redirect_uri())
            .with_client_name(product().display_name);
        if !scopes.is_empty() {
            request = request.with_scopes(scopes.iter().cloned());
        }
        if let Some(client_id) = client_id {
            request = request.with_preregistered_client(client_id);
            if let Some(secret) = self
                .store
                .oauth_client_secret(config)
                .map_err(|e| e.to_string())?
            {
                request = request.with_client_secret(secret);
            }
        }
        let session = oauth_step(
            async {
                AuthorizationSession::new(manager, request)
                    .await
                    .map_err(|(_, e)| e)
            },
            ctx,
        )
        .await
        .map_err(failure_text)?;

        let auth_url = reqwest::Url::parse(session.get_authorization_url())
            .map_err(|_| "the authorization server's sign-in address is invalid".to_owned())?;
        if !browser_url_allowed(&auth_url) {
            return Err(
                "the authorization server's sign-in page isn't HTTPS; refusing to open it".into(),
            );
        }
        let state = url_state(&auth_url)
            .ok_or_else(|| "the sign-in request is missing its state parameter".to_owned())?;
        open(auth_url.as_str())?;

        let redirect = tokio::time::timeout(SIGN_IN_TIMEOUT, callback.wait(&state, cancel))
            .await
            .map_err(|_| "sign-in timed out — try again".to_owned())??;
        oauth_step(session.handle_callback_url(&redirect), ctx)
            .await
            .map(|_| ())
            .map_err(failure_text)
    }

    /// Cancels an open sign-in; the server goes back to "sign-in required".
    pub fn cancel_sign_in(&self, id: &str) {
        if let Some(c) = self.inner.lock().expect("mcp lock").sign_ins.get(id) {
            c.cancel();
        }
    }

    /// Forgets the server's tokens and disconnects it. Tokens are cleared under the refresh
    /// lock, so a refresh already in flight on the old session can't write them back.
    pub async fn sign_out(&self, id: &str) -> crate::Result<()> {
        self.disconnect(id);
        let lock = self.refresh_lock(id);
        let _guard = lock.lock().await;
        self.store.clear_oauth_tokens(id)?;
        let needs_auth = self
            .store
            .get(id)
            .is_ok_and(|c| c.enabled && matches!(c.auth, McpAuth::OauthUser { .. }));
        {
            let mut inner = self.inner.lock().expect("mcp lock");
            inner.signed_in.remove(id);
            if needs_auth {
                inner
                    .status
                    .insert(id.to_owned(), McpServerStatus::NeedsAuth { reason: None });
            }
        }
        self.notify();
        Ok(())
    }

    /// Marks the server `Failed` if its transport dies (server exit, network drop). Bound
    /// to a specific `Live` so a watchdog can't outlive and flag a newer session.
    fn spawn_watchdog(self: &Arc<Self>, id: String, live: Arc<Live>) {
        let this = Arc::clone(self);
        self.handle.spawn(async move {
            loop {
                tokio::time::sleep(WATCHDOG_POLL).await;
                let current = this.inner.lock().expect("mcp lock").live.get(&id).cloned();
                match current {
                    Some(cur) if Arc::ptr_eq(&cur, &live) => {}
                    _ => return, // removed or replaced — this session is no longer ours
                }
                if live.service.is_closed() || live.service.is_transport_closed() {
                    let removed = {
                        let mut inner = this.inner.lock().expect("mcp lock");
                        match inner.live.get(&id) {
                            Some(cur) if Arc::ptr_eq(cur, &live) => {
                                inner.live.remove(&id).is_some()
                            }
                            _ => false,
                        }
                    };
                    if removed {
                        this.set_status(
                            &id,
                            McpServerStatus::Failed {
                                error:
                                    "connection lost — the server exited or closed the transport"
                                        .into(),
                            },
                        );
                    }
                    return;
                }
            }
        });
    }

    /// Applies `tools/list_changed` notifications to the live catalog, coalescing bursts
    /// into a single refetch. Bound to the session via `Weak<Live>`.
    fn spawn_tool_change_listener(
        self: &Arc<Self>,
        id: String,
        live: Weak<Live>,
        mut rx: mpsc::UnboundedReceiver<Peer<RoleClient>>,
    ) {
        let this = Arc::clone(self);
        self.handle.spawn(async move {
            while let Some(peer) = rx.recv().await {
                while rx.try_recv().is_ok() {}
                let Some(live) = live.upgrade() else { return };
                let still_current = this
                    .inner
                    .lock()
                    .expect("mcp lock")
                    .live
                    .get(&id)
                    .is_some_and(|cur| Arc::ptr_eq(cur, &live));
                if !still_current {
                    return;
                }
                let tools = tokio::time::timeout(CONNECT_TIMEOUT, peer.list_all_tools())
                    .await
                    .ok()
                    .and_then(std::result::Result::ok);
                if let Some(tools) = tools {
                    let still_current = this
                        .inner
                        .lock()
                        .expect("mcp lock")
                        .live
                        .get(&id)
                        .is_some_and(|cur| Arc::ptr_eq(cur, &live));
                    if !still_current {
                        return;
                    }
                    let count = {
                        let mut t = live.tools.lock().expect("tools lock");
                        *t = tools;
                        this.record_catalog(&id, &t);
                        t.len() as u32
                    };
                    this.set_status(&id, McpServerStatus::Connected { tool_count: count });
                }
            }
        });
    }

    /// Performs transport setup + handshake + initial tool list for one server.
    /// `attempt` ties this to a connect generation; if the server was disconnected
    /// meanwhile the partially-established session is abandoned.
    async fn establish(
        &self,
        config: &McpServerConfig,
        attempt: &Attempt,
    ) -> std::result::Result<Established, Classified> {
        let (tool_changed_tx, tool_changed_rx) = mpsc::unbounded_channel::<Peer<RoleClient>>();
        let epoch = attempt.epoch;
        // A local server's process, while this future owns it.
        let mut pid = None;
        let handler = AppClientHandler {
            info: client_config(),
            tool_changed: tool_changed_tx,
        };
        let failed = |e: crate::Error| Classified::failed(e.to_string());
        let mut ctx = AuthContext::new(&McpAuth::None, false, false);
        let mut renewal = None;

        let service = match config.transport {
            McpTransport::Stdio => {
                let env = super::stdio::build_env(&self.store, config).map_err(failed)?;
                // Known secret values, scrubbed from stderr before it reaches the log or UI.
                let secrets = self.store.secret_values(config);
                let spec = StdioServerSpec {
                    command: super::stdio::expand_tilde(&config.command),
                    // `~` in paths can't be expanded by the child (no shell runs).
                    args: config
                        .args
                        .iter()
                        .map(|a| super::stdio::expand_tilde(a))
                        .collect(),
                    cwd: config
                        .cwd
                        .as_deref()
                        .map(super::stdio::expand_tilde)
                        .map(std::path::PathBuf::from),
                    env,
                };
                // Windows: `Command::new("npx")` won't find `npx.cmd` via PATHEXT.
                #[cfg(windows)]
                let mut cmd = rmcp::transport::which_command(&spec.command)
                    .unwrap_or_else(|_| tokio::process::Command::new(&spec.command));
                #[cfg(not(windows))]
                let mut cmd = tokio::process::Command::new(&spec.command);
                cmd.args(&spec.args).env_clear().envs(&spec.env);
                if let Some(cwd) = &spec.cwd {
                    cmd.current_dir(cwd);
                }
                // Wrap so kill()/drop kills the whole process tree (e.g. `npx` → `node`),
                // not just the direct child.
                let mut cmd = process_wrap::tokio::CommandWrap::from(cmd);
                #[cfg(unix)]
                cmd.wrap(process_wrap::tokio::ProcessGroup::leader());
                #[cfg(windows)]
                cmd.wrap(process_wrap::tokio::JobObject);
                cmd.wrap(process_wrap::tokio::KillOnDrop);
                let (transport, stderr_stream) = TokioChildProcess::builder(cmd)
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .map_err(|e| {
                        Classified::failed(format!("failed to launch `{}`: {e}", spec.command))
                    })?;
                pid = transport.id();
                let guard = attempt.tree.guard(pid);
                // Drain stderr into a bounded, redacted tail for diagnostics + the log.
                let mut drained = None;
                if let Some(mut err) = stderr_stream {
                    let tail_buf = Arc::clone(&attempt.stderr);
                    let server = config.name.clone();
                    drained = Some(self.handle.spawn(async move {
                        use tokio::io::AsyncReadExt;
                        let mut buf = [0u8; 8192];
                        let mut pending = String::new();
                        loop {
                            let n = match err.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => n,
                            };
                            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
                            while let Some(pos) = pending.find('\n') {
                                let mut line: String = pending.drain(..=pos).collect();
                                line.pop();
                                push_stderr_line(&line, &tail_buf, &secrets, &server);
                            }
                            if pending.chars().count() > MAX_STDERR_LINE {
                                let line: String = pending.chars().take(MAX_STDERR_LINE).collect();
                                pending.clear();
                                push_stderr_line(&line, &tail_buf, &secrets, &server);
                            }
                        }
                        if !pending.trim().is_empty() {
                            push_stderr_line(&pending, &tail_buf, &secrets, &server);
                        }
                    }));
                }
                let started = within_start_limit(handler.serve(transport)).await;
                guard.disarm();
                match started? {
                    Ok(service) => service,
                    Err(e) => {
                        // It exited (or broke the protocol): its last output says why.
                        if let Some(drained) = drained {
                            let _ = tokio::time::timeout(STDERR_DRAIN, drained).await;
                        }
                        return Err(classify_init(&e, ctx));
                    }
                }
            }
            McpTransport::StreamableHttp => {
                let (_, headers) = self.store.resolved_entries(config).map_err(failed)?;
                let mut cfg = StreamableHttpClientTransportConfig::with_uri(config.url.clone());
                let mut map = HashMap::new();
                for (k, v) in headers {
                    let name = k
                        .parse::<reqwest::header::HeaderName>()
                        .map_err(|_| Classified::failed(format!("invalid header name `{k}`")))?;
                    let value = v.parse::<reqwest::header::HeaderValue>().map_err(|_| {
                        Classified::failed(format!("invalid header value for `{k}`"))
                    })?;
                    map.insert(name, value);
                }
                let has_headers = !map.is_empty();
                if has_headers {
                    cfg = cfg.custom_headers(map);
                }
                let timed_out = |_| {
                    Classified::failed(format!("handshake timed out after {CONNECT_TIMEOUT:?}"))
                };
                match &config.auth {
                    McpAuth::None => {
                        ctx = AuthContext::new(&config.auth, has_headers, false);
                        let transport =
                            StreamableHttpClientTransport::with_client(self.http.clone(), cfg);
                        tokio::time::timeout(CONNECT_TIMEOUT, handler.serve(transport))
                            .await
                            .map_err(timed_out)?
                            .map_err(|e| classify_init(&e, ctx))?
                    }
                    McpAuth::OauthUser { client_id, .. } => {
                        let store = self.credential_store(&config.id);
                        let had_tokens = store
                            .load_sync()
                            .map_err(failed)?
                            .is_some_and(|c| c.token_response.is_some());
                        ctx = AuthContext::new(&config.auth, has_headers, had_tokens);
                        // Stored tokens mean signed in even if this connect fails for
                        // another reason (offline), so Sign out stays available.
                        if had_tokens {
                            self.inner
                                .lock()
                                .expect("mcp lock")
                                .signed_in
                                .insert(config.id.clone());
                        }
                        if !had_tokens {
                            // Never contact the server (or open a browser) without a sign-in.
                            return Err(Classified {
                                failure: Failure::NeedsAuth(None),
                                challenge: None,
                            });
                        }
                        let mut manager =
                            oauth_step(build_manager(&config.url, self.http.clone(), store), ctx)
                                .await?;
                        if !oauth_step(manager.initialize_from_store(), ctx).await? {
                            return Err(Classified {
                                failure: Failure::NeedsAuth(Some(
                                    "The server's authorization server changed — sign in again."
                                        .into(),
                                )),
                                challenge: None,
                            });
                        }
                        // `initialize_from_store` restores a public client; re-apply the
                        // secret of a pre-registered confidential client for refreshes.
                        if let (Some(client_id), Some(secret)) = (
                            client_id,
                            self.store.oauth_client_secret(config).map_err(failed)?,
                        ) {
                            let (stored_id, _) = oauth_step(manager.get_credentials(), ctx).await?;
                            if stored_id == *client_id {
                                manager
                                    .configure_client(
                                        OAuthClientConfig::new(client_id, config.url.clone())
                                            .with_client_secret(secret),
                                    )
                                    .map_err(|e| classify_auth(&e, ctx))?;
                            }
                        }
                        let client = AuthClient::new(self.http.clone(), manager);
                        let transport = StreamableHttpClientTransport::with_client(client, cfg);
                        tokio::time::timeout(CONNECT_TIMEOUT, handler.serve(transport))
                            .await
                            .map_err(timed_out)?
                            .map_err(|e| classify_init(&e, ctx))?
                    }
                    McpAuth::OauthClientCredentials {
                        client_id, scopes, ..
                    } => {
                        ctx = AuthContext::new(&config.auth, has_headers, false);
                        let secret = self
                            .store
                            .oauth_client_secret(config)
                            .map_err(failed)?
                            .ok_or_else(|| {
                                Classified::failed(
                                    "The client secret is missing — enter it under Authentication.",
                                )
                            })?;
                        let cc = ClientCredentialsConfig::ClientSecret {
                            client_id: client_id.clone(),
                            client_secret: secret,
                            scopes: scopes.clone(),
                            resource: Some(config.url.clone()),
                        };
                        let store = self.credential_store(&config.id);
                        let stored = store.load_sync().map_err(failed)?;
                        let mut manager =
                            oauth_step(build_manager(&config.url, self.http.clone(), store), ctx)
                                .await?;
                        let resolution = oauth_step(manager.resolve_metadata(), ctx).await?;
                        manager.set_metadata(resolution.metadata);
                        manager
                            .validate_client_credentials_metadata(&cc)
                            .and_then(|_| manager.configure_client_credentials(&cc))
                            .map_err(|e| classify_auth(&e, ctx))?;
                        // Reuse a stored token with enough life left; else exchange.
                        let reusable = stored
                            .filter(|s| s.client_id == *client_id && s.token_response.is_some())
                            .and_then(|s| token_remaining(&s))
                            .filter(|left| *left > RENEW_MARGIN);
                        let reused = reusable.is_some();
                        let remaining = match reusable {
                            Some(left) => Some(left),
                            None => {
                                let token =
                                    oauth_step(manager.exchange_client_credentials(&cc), ctx)
                                        .await?;
                                expires_in(&token)
                            }
                        };
                        let client = AuthClient::new(self.http.clone(), manager);
                        renewal = Some(Renewal {
                            manager: Arc::clone(&client.auth_manager),
                            config: cc,
                            remaining,
                        });
                        let transport = StreamableHttpClientTransport::with_client(client, cfg);
                        tokio::time::timeout(CONNECT_TIMEOUT, handler.serve(transport))
                            .await
                            .map_err(timed_out)?
                            .map_err(|e| {
                                // A reused token may have been revoked; drop it so the
                                // next connect exchanges for a fresh one.
                                if reused {
                                    let _ = self.store.clear_oauth_tokens(&config.id);
                                }
                                classify_init(&e, ctx)
                            })?
                    }
                }
            }
        };

        let superseded = || Classified::failed("connect superseded");
        if !self.is_current(&config.id, epoch) {
            return Err(superseded());
        }
        let guard = attempt.tree.guard(pid);
        let listed = tokio::time::timeout(CONNECT_TIMEOUT, service.list_all_tools()).await;
        guard.disarm();
        let tools = listed
            .map_err(|_| Classified::failed("tools/list timed out"))?
            .map_err(|e| classify_service(&e, ctx))?;
        if !self.is_current(&config.id, epoch) {
            return Err(superseded());
        }
        let info = service.peer_info();
        let server_impl = info.as_ref().and_then(|i| i.server_info.as_ref());
        let server_info = server_impl
            .map(|s| format!("{} {}", s.name, s.version))
            .unwrap_or_else(|| config.name.clone());
        let meta = ServerMeta::from_handshake(
            server_impl,
            info.as_ref().and_then(|i| i.instructions.as_deref()),
        );

        Ok(Established {
            live: Live {
                service,
                tools: Mutex::new(tools),
                server_info,
                meta,
            },
            tool_changed_rx,
            renewal,
        })
    }

    /// The MCP side of a run's tool snapshot: non-blocked tools from connected, enabled
    /// servers, their prompt briefs and the names of disabled ones. `scope` (the run's chat
    /// or agent, which must be installed with `set_scope`) decides which servers/tools are
    /// offered and their policies; calls are checked again against it at dispatch. Tools
    /// are named through `namer` in config order so names stay stable across turns.
    pub(crate) fn collect_tools(&self, scope: &PermissionScope, namer: &mut ToolNamer) -> McpTools {
        let policies = self.scope_policies(scope);
        let settings = self.store.settings();
        let mut catalog = Vec::new();
        let mut briefs = Vec::new();
        let mut all_disabled = Vec::new();
        if matches!(&policies, ScopePolicies::Agent(s) if s.is_empty()) {
            return McpTools {
                entries: catalog,
                briefs,
                disabled: all_disabled,
                settings,
            };
        }
        {
            let inner = self.inner.lock().expect("mcp lock");
            for config in self.store.list() {
                if !config.enabled {
                    continue;
                }
                let Some(live) = inner.live.get(&config.id) else {
                    continue;
                };
                if !policies.allows_server(&config.id) {
                    // Still feed the namer so exposed names match unfiltered runs.
                    for t in live.tools.lock().expect("tools lock").iter() {
                        namer.name(&config.name, &t.name);
                    }
                    continue;
                }
                let mut count = 0usize;
                let mut skipped = 0usize;
                let mut disabled = Vec::new();
                let mut disabled_extra = 0usize;
                for t in live.tools.lock().expect("tools lock").iter() {
                    // Name every tool in list order so exposed names stay stable when tools
                    // are disabled or skipped.
                    let exposed = namer.name(&config.name, &t.name);
                    let global = self.store.policy_for(&config.id, &t.name);
                    let Some(resolved) = policies.resolve(&config.id, &t.name, global) else {
                        continue;
                    };
                    if resolved.policy == ToolPolicy::Block {
                        // Named but never defined: the model can explain it's disabled.
                        if disabled.len() < MAX_DISABLED_LISTED {
                            disabled.push(exposed.clone());
                        } else {
                            disabled_extra += 1;
                        }
                        all_disabled.push(exposed);
                        continue;
                    }
                    if count >= MAX_TOOLS_PER_SERVER {
                        continue;
                    }
                    let schema_json = serde_json::to_string(&t.input_schema).unwrap_or_default();
                    if schema_json.len() > MAX_TOOL_SCHEMA_CHARS {
                        skipped += 1;
                        continue;
                    }
                    // Server-provided descriptions are untrusted content; bound them.
                    let description: String = t
                        .description
                        .as_deref()
                        .or(t.title.as_deref())
                        .unwrap_or("")
                        .chars()
                        .take(MAX_TOOL_DESC_CHARS)
                        .collect();
                    let def_tokens = estimate_tokens(&exposed)
                        + estimate_tokens(&description)
                        + estimate_tokens(&schema_json)
                        + 8;
                    count += 1;
                    catalog.push(ToolEntry {
                        spec: ToolSpec {
                            name: exposed,
                            description,
                            parameters: Value::Object((*t.input_schema).clone()),
                        },
                        server_id: config.id.clone(),
                        server_name: config.name.clone(),
                        tool: t.name.to_string(),
                        def_tokens,
                    });
                }
                if skipped > 0 {
                    tracing::warn!(server = %config.name, skipped, "skipped tools with oversized schemas");
                }
                if count == 0
                    && disabled.is_empty()
                    && disabled_extra == 0
                    && matches!(policies, ScopePolicies::Agent(_))
                {
                    continue;
                }
                // Untrusted guidance: only the accepted version, and only for a server
                // whose tools this run can actually call.
                let instructions = live.meta.instructions.clone().filter(|_| {
                    count > 0
                        && self
                            .store
                            .instructions_status(&config.id, live.meta.signature())
                            == InstructionsStatus::Included
                });
                briefs.push(ServerBrief {
                    name: config.name.clone(),
                    tool_count: count,
                    instructions,
                    disabled,
                    disabled_extra,
                });
            }
        }
        McpTools {
            entries: catalog,
            briefs,
            disabled: all_disabled,
            settings,
        }
    }

    /// A run's dispatch host for MCP tools in `scope`.
    pub(crate) fn scoped_host(self: &Arc<Self>, scope: PermissionScope) -> Arc<dyn ToolHost> {
        Arc::new(ScopedHost {
            mcp: Arc::clone(self),
            scope,
        })
    }
}

/// See `McpManager::collect_tools`.
pub(crate) struct McpTools {
    pub entries: Vec<ToolEntry>,
    pub briefs: Vec<ServerBrief>,
    /// Exposed names of tools blocked in the scope.
    pub disabled: Vec<String>,
    pub settings: ToolSettings,
}

/// A run's view of the manager: policies resolve in the run's permission scope (chat or
/// agent) at dispatch time, and approval-card grants are written to that scope.
struct ScopedHost {
    mcp: Arc<McpManager>,
    scope: PermissionScope,
}

impl ToolHost for ScopedHost {
    fn policy(&self, server_id: &str, tool: &str) -> ToolPolicy {
        let sig = self.mcp.current_signature(server_id, tool);
        self.mcp
            .scoped_policy(&self.scope, server_id, tool, sig.as_deref())
    }

    fn set_policy(&self, server_id: &str, tool: &str, policy: ToolPolicy) {
        self.mcp.grant(&self.scope, server_id, tool, policy)
    }

    fn call(
        &self,
        server_id: &str,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> ToolFuture {
        self.mcp.call_tool(server_id, tool, arguments, cancel)
    }
}

impl McpManager {
    /// `call_tool` abandons its request on drop, which makes rmcp send
    /// `notifications/cancelled` — so the coordinator's timeout/cancel path (which drops
    /// this future) already notifies the server; `_cancel` only short-circuits locally.
    fn call_tool(
        &self,
        server_id: &str,
        tool: &str,
        arguments: Value,
        _cancel: CancellationToken,
    ) -> ToolFuture {
        let live = self
            .inner
            .lock()
            .expect("mcp lock")
            .live
            .get(server_id)
            .cloned();
        let tool = tool.to_owned();
        let timeout = self
            .store
            .get(server_id)
            .map(|c| Duration::from_secs(c.call_timeout_secs.max(1)))
            .unwrap_or_else(|_| Duration::from_secs(120));
        Box::pin(async move {
            let Some(live) = live else {
                return ToolOutput::text(
                    "the server is not connected (reconnect it in Connections)",
                    true,
                );
            };
            let mut params = CallToolRequestParams::new(tool.clone());
            if let Some(args) = arguments.as_object().cloned() {
                params = params.with_arguments(args);
            }
            match tokio::time::timeout(timeout, live.service.call_tool(params)).await {
                Err(_) => {
                    ToolOutput::text(format!("tool `{tool}` timed out after {timeout:?}"), true)
                }
                Ok(Err(e)) => ToolOutput::text(
                    if live.service.is_transport_closed() {
                        format!("tool `{tool}` failed: the server disconnected")
                    } else {
                        format!("tool `{tool}` failed: {e}")
                    },
                    true,
                ),
                Ok(Ok(result)) => {
                    let content = serde_json::to_value(&result.content)
                        .unwrap_or_else(|_| Value::Array(Vec::new()));
                    let is_error = result.is_error.unwrap_or(false);
                    if content.as_array().is_some_and(|a| !a.is_empty()) {
                        ToolOutput { content, is_error }
                    } else if let Some(structured) = &result.structured_content {
                        ToolOutput::text(structured.to_string(), is_error)
                    } else {
                        ToolOutput::text("(tool returned no content)", is_error)
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::resolve_data_root;
    use crate::secrets::MemorySecretStore;

    fn manager() -> Arc<McpManager> {
        let tmp = std::env::temp_dir().join(format!("opengent-mgr-{}", uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp)).unwrap();
        let store = McpStore::load(&root, Arc::new(MemorySecretStore::default())).unwrap();
        McpManager::new(
            store,
            crate::http::client().unwrap(),
            tokio::runtime::Handle::current(),
            || {},
        )
    }

    #[tokio::test]
    async fn disconnect_invalidates_an_in_flight_connect() {
        let m = manager();
        let epoch = m.next_epoch("s");
        assert!(m.is_current("s", epoch));
        m.disconnect("s");
        assert!(
            !m.is_current("s", epoch),
            "a superseded connect must fail the currency check"
        );
        assert!(!m.is_current("never-connected", u64::MAX));
    }

    #[tokio::test(start_paused = true)]
    async fn a_local_start_gets_five_minutes() {
        let slow = tokio::time::sleep(Duration::from_secs(299));
        assert!(within_start_limit(slow).await.is_ok());
        let began = tokio::time::Instant::now();
        let Err(e) = within_start_limit(std::future::pending::<()>()).await else {
            panic!("must time out");
        };
        assert_eq!(began.elapsed(), Duration::from_secs(300));
        assert_eq!(
            failure_text(e),
            "the server didn't finish starting within 5 minutes"
        );
    }

    fn view(m: &McpManager, id: &str) -> McpServerView {
        m.list_views()
            .into_iter()
            .find(|v| v.config.id == id)
            .unwrap()
    }

    #[cfg(unix)]
    mod starting {
        use super::*;

        async fn until(what: &str, mut done: impl FnMut() -> bool) {
            for _ in 0..500 {
                if done() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("timed out waiting until {what}");
        }

        fn alive(pid: i32) -> bool {
            // SAFETY: signal 0 only checks that the process exists.
            unsafe { libc::kill(pid, 0) == 0 }
        }

        fn script(m: &McpManager, body: &str) -> String {
            let name = uuid::Uuid::new_v4().to_string();
            let id = server(m, &name, &[]);
            m.store()
                .save(crate::mcp::McpServerInput {
                    id: Some(id.clone()),
                    name,
                    transport: McpTransport::Stdio,
                    command: format!("/bin/sh -c '{body}'"),
                    env: Vec::new(),
                    cwd: None,
                    url: String::new(),
                    headers: Vec::new(),
                    auth: Default::default(),
                    default_policy: ToolPolicy::Ask,
                    call_timeout_secs: 60,
                })
                .unwrap();
            id
        }

        /// Never answers, like an installer that is still downloading, with a grandchild
        /// that ignores a closed stdin. Prints both process ids.
        const HANGS: &str = "sleep 600 & echo pids $$ $! >&2; wait";

        async fn start(m: &Arc<McpManager>) -> (String, tokio::task::JoinHandle<()>, Vec<i32>) {
            let id = script(m, HANGS);
            let (this, server) = (Arc::clone(m), id.clone());
            let task = tokio::spawn(async move { this.connect(&server).await });
            until("the server printed its ids", || {
                !view(m, &id).stderr_tail.is_empty()
            })
            .await;
            let v = view(m, &id);
            assert_eq!(v.status, McpServerStatus::Connecting);
            assert!(v.connecting_secs.is_some());
            let pids: Vec<i32> = v.stderr_tail[0]
                .split_whitespace()
                .skip(1)
                .map(|p| p.parse().unwrap())
                .collect();
            assert!(pids.len() == 2 && pids.iter().all(|p| alive(*p)));
            (id, task, pids)
        }

        async fn stopped(task: tokio::task::JoinHandle<()>, pids: &[i32]) {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("connect returns once cancelled")
                .unwrap();
            until("the process tree is gone", || {
                pids.iter().all(|p| !alive(*p))
            })
            .await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn cancelling_stops_the_process_tree() {
            let m = manager();
            let (id, task, pids) = start(&m).await;
            m.cancel_connect(&id);
            stopped(task, &pids).await;
            let v = view(&m, &id);
            assert_eq!(v.status, McpServerStatus::Idle);
            assert_eq!(v.connecting_secs, None);
            assert!(v.config.enabled);
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn disabling_removing_and_exiting_stop_the_process_tree() {
            let m = manager();
            let (id, task, pids) = start(&m).await;
            m.store().set_enabled(&id, false).unwrap();
            m.disconnect(&id);
            stopped(task, &pids).await;
            assert_eq!(view(&m, &id).status, McpServerStatus::Disabled);

            let (id, task, pids) = start(&m).await;
            m.store().delete(&id).unwrap();
            m.disconnect(&id);
            stopped(task, &pids).await;

            let (_, task, pids) = start(&m).await;
            m.shutdown();
            stopped(task, &pids).await;
        }

        /// The app may exit right after `shutdown`, before any task runs again.
        #[tokio::test]
        async fn exit_kills_without_waiting_for_the_runtime() {
            let m = manager();
            let (_, task, pids) = start(&m).await;
            m.shutdown();
            // Blocks this single-threaded runtime, so only `shutdown` can have done it. The
            // leader stays a zombie until it is reaped; the grandchild goes to init.
            let deadline = Instant::now() + Duration::from_secs(5);
            while alive(pids[1]) {
                assert!(Instant::now() < deadline, "the grandchild survived");
                std::thread::sleep(Duration::from_millis(10));
            }
            stopped(task, &pids).await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn reconnecting_or_aborting_leaves_no_earlier_start_behind() {
            let m = manager();
            let (id, first, pids) = start(&m).await;
            let (this, server) = (Arc::clone(&m), id.clone());
            let second = tokio::spawn(async move { this.connect(&server).await });
            stopped(first, &pids).await;
            until("the second start is running", || {
                !view(&m, &id).stderr_tail.is_empty()
            })
            .await;
            assert_eq!(view(&m, &id).status, McpServerStatus::Connecting);
            // As the CLI does once it stops waiting for its servers.
            let pid: i32 = view(&m, &id).stderr_tail[0]
                .split_whitespace()
                .nth(2)
                .unwrap()
                .parse()
                .unwrap();
            second.abort();
            until("the aborted start is gone", || !alive(pid)).await;
            assert_eq!(view(&m, &id).connecting_secs, None);
        }

        /// Takes 40 s: `cargo test -p agent-core --lib slow_first_start -- --ignored`.
        #[tokio::test]
        #[ignore = "takes 40 s and requires node"]
        async fn live_slow_first_start_connects() {
            let m = manager();
            let mock = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/dev/mock-mcp-server.mjs"
            );
            let id = script(&m, &format!("exec node \"{mock}\" --start-delay 40"));
            let began = Instant::now();
            m.connect(&id).await;
            assert!(began.elapsed() > CONNECT_TIMEOUT);
            let v = view(&m, &id);
            assert!(
                matches!(v.status, McpServerStatus::Connected { tool_count: 5 }),
                "{:?}: {:?}",
                v.status,
                v.stderr_tail
            );
            m.shutdown();
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_command_that_exits_fails_at_once_and_keeps_its_output() {
            let m = manager();
            let id = script(&m, "echo no such package >&2; exit 1");
            tokio::time::timeout(Duration::from_secs(10), m.connect(&id))
                .await
                .expect("fails without waiting for the limit");
            let v = view(&m, &id);
            assert!(matches!(v.status, McpServerStatus::Failed { .. }));
            assert_eq!(v.stderr_tail, ["no such package"]);
            assert_eq!(v.connecting_secs, None);
        }
    }

    fn server(m: &McpManager, name: &str, tools: &[(&str, &str)]) -> String {
        let id = m
            .store()
            .save(super::super::McpServerInput {
                id: None,
                name: name.into(),
                transport: McpTransport::Stdio,
                command: "true".into(),
                env: Vec::new(),
                cwd: None,
                url: String::new(),
                headers: Vec::new(),
                auth: Default::default(),
                default_policy: ToolPolicy::Ask,
                call_timeout_secs: 60,
            })
            .unwrap()
            .id;
        m.store()
            .set_catalog(
                &id,
                tools
                    .iter()
                    .map(|(n, sig)| KnownTool {
                        name: (*n).into(),
                        title: None,
                        description: None,
                        access: ToolAccess::Unannotated,
                        signature: (*sig).into(),
                    })
                    .collect(),
            )
            .unwrap();
        id
    }

    #[tokio::test]
    async fn scoped_policies_pin_per_scope_and_respect_the_ceiling() {
        use super::super::permissions::ChatToolOverrides;
        use crate::domain::ChatId;
        let m = manager();
        let id = server(&m, "fs", &[("read", "sig-r"), ("rm", "sig-rm")]);
        let chat = PermissionScope::Chat(ChatId::new());
        let mut o = ChatToolOverrides::default();
        o.set_tool(&id, "read", Some(ToolPolicy::AlwaysAllow));
        o.set_tool(&id, "rm", Some(ToolPolicy::AlwaysAllow));
        m.store()
            .set_tool_policy(&id, "rm", ToolPolicy::Block, None)
            .unwrap();
        m.set_scope(chat, ScopePolicies::Chat(o.clone()));
        // Pinned from the cached definition when the scope was installed.
        assert_eq!(
            m.scoped_policy(&chat, &id, "read", Some("sig-r")),
            ToolPolicy::AlwaysAllow
        );
        assert_eq!(
            m.scoped_policy(&chat, &id, "read", Some("changed")),
            ToolPolicy::Ask
        );
        assert_eq!(
            m.scoped_policy(&chat, &id, "rm", Some("sig-rm")),
            ToolPolicy::Block,
            "a global Disable is a ceiling"
        );
        // Global stays Ask: the chat grant didn't leak.
        assert_eq!(
            m.store().effective_policy(&id, "read", Some("sig-r")),
            ToolPolicy::Ask
        );
        // Turned off in the chat (e.g. mid-run): blocked at dispatch.
        o.set_server_off(&id, true);
        m.set_scope(chat, ScopePolicies::Chat(o));
        assert_eq!(
            m.scoped_policy(&chat, &id, "read", Some("sig-r")),
            ToolPolicy::Block
        );
        // Unknown scope fails closed.
        let gone = PermissionScope::Chat(ChatId::new());
        assert_eq!(
            m.scoped_policy(&gone, &id, "read", Some("sig-r")),
            ToolPolicy::Ask
        );
        // Disabled connection: nothing is callable.
        m.store().set_enabled(&id, false).unwrap();
        m.set_scope(gone, ScopePolicies::Chat(Default::default()));
        assert_eq!(
            m.scoped_policy(&gone, &id, "read", Some("sig-r")),
            ToolPolicy::Block
        );
    }

    #[tokio::test]
    async fn scope_grant_copies_a_stale_global_pin() {
        use crate::agents::AgentServerAccess;
        use crate::domain::AgentId;
        let m = manager();
        let id = server(&m, "fs", &[("t", "sig-old")]);
        // Global allow pinned at sig-old; the tool then changed to sig-new.
        m.store()
            .set_tool_policy(&id, "t", ToolPolicy::AlwaysAllow, Some("sig-old".into()))
            .unwrap();
        m.store()
            .set_catalog(
                &id,
                vec![KnownTool {
                    name: "t".into(),
                    title: None,
                    description: None,
                    access: ToolAccess::ReadOnly,
                    signature: "sig-new".into(),
                }],
            )
            .unwrap();
        let agent = PermissionScope::Agent(AgentId::new());
        let mut access = AgentServerAccess {
            server_id: id.clone(),
            tools: None,
            default_policy: Some(ToolPolicy::Ask),
            policies: Default::default(),
        };
        access.policies.insert("t".into(), ToolPolicy::AlwaysAllow);
        m.set_scope(agent, ScopePolicies::Agent(vec![access]));
        assert_eq!(
            m.scoped_policy(&agent, &id, "t", Some("sig-new")),
            ToolPolicy::Ask,
            "copying the connection's Allow must not re-validate a changed tool"
        );
        let view = m.list_scoped(&agent);
        assert!(view[0].tools[0].changed && view[0].in_scope);
        // An approval-card grant re-pins to what the user approved (live definition).
        m.store()
            .pin_scoped(&agent.key(), &id, "t", Some("sig-new".into()));
        assert_eq!(
            m.scoped_policy(&agent, &id, "t", Some("sig-new")),
            ToolPolicy::AlwaysAllow
        );
        m.remove_scope(agent);
        assert_eq!(
            m.scoped_policy(&agent, &id, "t", Some("sig-new")),
            ToolPolicy::Ask
        );
    }

    /// The CLI's store: Allow settings made in the app (connection, chat override, agent)
    /// are honored against the stored pins, but a changed or never-pinned tool asks, and
    /// nothing — not even in memory — gets pinned.
    #[tokio::test]
    async fn read_only_store_honors_stored_pins_and_creates_none() {
        use super::super::permissions::ChatToolOverrides;
        use crate::agents::AgentServerAccess;
        use crate::domain::{AgentId, ChatId};
        use ToolPolicy::*;

        let tmp = std::env::temp_dir().join(format!("opengent-ro-{}", uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp)).unwrap();
        let secrets: Arc<dyn crate::secrets::SecretStore> = Arc::new(MemorySecretStore::default());
        let manager = |store| {
            McpManager::new(
                store,
                crate::http::client().unwrap(),
                tokio::runtime::Handle::current(),
                || {},
            )
        };
        // What the app stored.
        let app = manager(McpStore::load(&root, secrets.clone()).unwrap());
        let id = server(
            &app,
            "fs",
            &[
                ("a", "sig-a"),
                ("b", "sig-b"),
                ("c", "sig-c"),
                ("d", "sig-d"),
                ("n", "sig-n"),
            ],
        );
        app.store()
            .set_tool_policy(&id, "a", AlwaysAllow, Some("sig-a".into()))
            .unwrap();
        app.store()
            .set_tool_policy(&id, "n", AlwaysAllow, None)
            .unwrap();
        let chat = PermissionScope::Chat(ChatId::new());
        let mut o = ChatToolOverrides::default();
        o.set_tool(&id, "b", Some(AlwaysAllow));
        app.set_scope(chat, ScopePolicies::Chat(o.clone()));
        let agent = PermissionScope::Agent(AgentId::new());
        let mut access = AgentServerAccess {
            server_id: id.clone(),
            tools: None,
            default_policy: Some(Ask),
            policies: Default::default(),
        };
        access.policies.insert("c".into(), AlwaysAllow);
        let agent_policies = ScopePolicies::Agent(vec![access]);
        app.set_scope(agent, agent_policies.clone());
        drop(app);
        let file = tmp.join("mcp.json");
        let before = std::fs::read(&file).unwrap();

        let cli = manager(McpStore::load_read_only(&root, secrets).unwrap());
        assert!(cli.store().is_read_only());
        cli.set_scope(chat, ScopePolicies::Chat(o.clone()));
        cli.set_scope(agent, agent_policies);
        let p = |scope: &PermissionScope, tool: &str, sig: &str| {
            cli.scoped_policy(scope, &id, tool, Some(sig))
        };
        assert_eq!(
            p(&chat, "a", "sig-a"),
            AlwaysAllow,
            "connection-level Allow"
        );
        assert_eq!(p(&chat, "b", "sig-b"), AlwaysAllow, "chat override Allow");
        assert_eq!(p(&agent, "c", "sig-c"), AlwaysAllow, "agent Allow");
        assert_eq!(p(&chat, "a", "changed"), Ask, "changed definition");
        assert_eq!(p(&chat, "b", "changed"), Ask);
        assert_eq!(p(&agent, "c", "changed"), Ask);
        assert_eq!(p(&chat, "n", "sig-n"), Ask, "no stored pin");
        assert_eq!(
            p(&chat, "n", "sig-n"),
            Ask,
            "and none was created by asking"
        );
        // A chat grant the app never pinned (e.g. edited in the database) asks too.
        let fresh = PermissionScope::Chat(ChatId::new());
        let mut o2 = ChatToolOverrides::default();
        o2.set_tool(&id, "d", Some(AlwaysAllow));
        cli.set_scope(fresh, ScopePolicies::Chat(o2));
        assert_eq!(p(&fresh, "d", "sig-d"), Ask);
        // Catalog updates and every mutator leave the file alone.
        cli.store().set_catalog(&id, Vec::new()).unwrap();
        assert_eq!(
            cli.store().catalog(&id).len(),
            5,
            "catalog unchanged in memory"
        );
        assert!(cli.store().set_enabled(&id, false).is_err());
        assert!(cli.store().set_default_policy(&id, AlwaysAllow).is_err());
        assert!(cli
            .store()
            .set_tool_policy(&id, "d", AlwaysAllow, None)
            .is_err());
        cli.store()
            .pin_scoped(&fresh.key(), &id, "d", Some("sig-d".into()));
        assert_eq!(p(&fresh, "d", "sig-d"), Ask);
        cli.remove_scope(chat);
        assert_eq!(
            std::fs::read(&file).unwrap(),
            before,
            "mcp.json is byte-identical"
        );
        std::fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn stderr_tail_redacts_secrets_and_caps_lines() {
        let tail = Mutex::new(VecDeque::new());
        let secrets = vec!["sekret-token".to_string()];
        push_stderr_line("boom sekret-token happened", &tail, &secrets, "s");
        let long = "x".repeat(MAX_STDERR_LINE + 64);
        push_stderr_line(&long, &tail, &secrets, "s");
        let t = tail.lock().unwrap();
        assert!(t[0].contains("[redacted]") && !t[0].contains("sekret-token"));
        assert_eq!(t[1].chars().count(), MAX_STDERR_LINE);
    }
}
