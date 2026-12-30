//! Built-in ("native") tools: first-party file tools that work with no MCP server.
//!
//! Every run gets a private per-chat workspace (`<data root>/workspaces/<chat id>/`, with the
//! chat's attachments copied into `inputs/`), plus folders the user granted with the native
//! folder picker — per plain chat (`chats.native_tools`) or per agent (its config). Models
//! only ever see relative paths: `notes.txt` is in the workspace, `@<alias>/src/x.rs` is in a
//! granted folder. `paths` is the single resolver every tool goes through.
//!
//! Permissions use the regular scopes (`mcp::permissions`) under the reserved server id
//! `NATIVE_SERVER_ID`; the global policies (a default plus per-tool entries, where Disable
//! is a ceiling) come from Settings → Native tools.

pub(crate) mod command;
pub(crate) mod files;
mod folders;
pub mod git;
mod host;
mod location;
pub mod network;
pub(crate) mod paths;
pub mod preview;
mod search;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::config::DataRoot;
use crate::domain::ChatId;
use crate::mcp::{PermissionScope, ToolInfo};
use crate::sandbox::{Probe, Sandbox, SandboxStatus};
use crate::settings::{CommandNetwork, NativeToolsSettings};
use crate::storage::agents as agents_repo;
use crate::storage::chats as chats_repo;
use crate::Result;

pub(crate) use files::READ_FILE;
pub use folders::MAX_FOLDERS;
pub(crate) use host::BuiltinHost;
pub use host::{scoped_views, ArtifactsBrief, BuiltinBrief, NativeBrief, NetworkBrief};
pub use location::NativeFileLocation;
pub(crate) use search::SEARCH_FILES;

/// Reserved server id of the built-in file tools in permission scopes.
pub const NATIVE_SERVER_ID: &str = "builtin:native";
/// Reserved server id of the built-in artifact tools (`show_chart`) in permission scopes.
pub const ARTIFACTS_SERVER_ID: &str = "builtin:artifacts";
/// How the built-in tools are labeled to the user and the model.
pub const NATIVE_DISPLAY_NAME: &str = "Native tools";

/// Model-facing names that MCP tools may never take, including ones later built-ins will use.
pub const RESERVED_TOOL_NAMES: &[&str] = &[
    "read_file",
    "write_file",
    "edit_file",
    "list_files",
    "preview_data",
    "search_files",
    "run_command",
    "show_chart",
    "show_canvas",
];

/// Every native tool, in the order Settings and the Tools menu list them: the read-only file
/// tools, then the ones that write, then `run_command` (offered only while commands are
/// allowed, see `commands_allowed`).
pub(crate) const TOOLS: [files::ToolDef; 7] = [
    files::TOOLS[0],
    files::TOOLS[1],
    files::TOOLS[2],
    search::TOOL,
    files::TOOLS[3],
    files::TOOLS[4],
    command::TOOL,
];

pub(crate) fn def(name: &str) -> Option<&'static files::ToolDef> {
    TOOLS.iter().find(|t| t.name == name)
}

/// Tools that are Allow only through their own per-tool entry: a group-wide Allow (in Settings,
/// a chat or an agent) never covers them. `run_command` runs shell commands, possibly unsandboxed.
pub fn needs_explicit_allow(server_id: &str, tool: &str) -> bool {
    server_id == NATIVE_SERVER_ID && tool == command::RUN_COMMAND
}

/// The tools whose permissions `tool` takes, the stricter of them, where it has none of its
/// own. `search_files` reads file contents as `read_file` does and reveals names and sizes as
/// `list_files` does, from the same folders, so until it is set on its own it lets through no
/// more than both: a user who restricted either gets the same for search, and agents saved
/// before search existed can use it unattended where they read and list unattended. How each
/// level applies it is in `NativeToolsSettings::policy` and `ScopePolicies::policy_for` (a
/// chat's entries only tighten; an agent whose *New tools* is Off keeps it off). Never for an
/// MCP server (its tools aren't ours to vouch for), and never chained. Pinned with the UI's
/// `policyFallback` by `src/features/native/policy-fallback.json`.
pub fn policy_fallback(server_id: &str, tool: &str) -> &'static [&'static str] {
    if server_id == NATIVE_SERVER_ID && tool == search::SEARCH_FILES {
        &[files::READ_FILE, files::LIST_FILES]
    } else {
        &[]
    }
}

/// Server ids that belong to built-in tools rather than MCP connections.
pub fn is_reserved_server(id: &str) -> bool {
    id == NATIVE_SERVER_ID || id == ARTIFACTS_SERVER_ID
}

/// Folders a chat's or agent's native tools may use besides the workspace, and the domains
/// its commands may reach besides Settings' allowed domains.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct NativeToolsConfig {
    #[serde(default)]
    pub folders: Vec<NativeFolder>,
    /// Canonical `crate::sandbox::network` rules, changed only through `network`'s
    /// `add_domain`/`remove_domain` (and an "Always allow" answer).
    #[serde(default)]
    pub domains: Vec<String>,
}

/// A user-granted folder. Picked natively, so `path` never comes from the webview; the
/// model only sees `@<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct NativeFolder {
    /// Alias the model addresses it by (`@name/...`), unique in its scope.
    pub name: String,
    /// Canonical absolute path, as validated when granted.
    pub path: String,
    /// Write tools may change files in it; read-only otherwise.
    pub writable: bool,
}

/// A scope's folders: an agent's, or a plain chat's (an agent chat uses its agent's).
pub fn load_config(
    conn: &rusqlite::Connection,
    scope: PermissionScope,
) -> Result<NativeToolsConfig> {
    match scope {
        PermissionScope::Agent(id) => Ok(agents_repo::get_agent(conn, id)?.native_tools),
        PermissionScope::Chat(id) => {
            if chats_repo::get_summary(conn, id)?.agent_id.is_some() {
                return Err(crate::Error::InvalidInput(
                    "an agent chat uses its agent's folders".into(),
                ));
            }
            Ok(chats_repo::get_native_tools(conn, id)?.unwrap_or_default())
        }
    }
}

/// The folders a chat's runs use: its agent's for an agent chat, else the chat's own.
/// Picks the scope, then loads through `load_config` so per-scope loading lives in one place.
pub fn config_for_chat(conn: &rusqlite::Connection, chat_id: ChatId) -> Result<NativeToolsConfig> {
    let scope = match chats_repo::get_summary(conn, chat_id)?.agent_id {
        Some(agent) => PermissionScope::Agent(agent),
        None => PermissionScope::Chat(chat_id),
    };
    load_config(conn, scope)
}

/// Stores a scope's folders (validated by the caller).
pub fn store_config(
    conn: &rusqlite::Connection,
    scope: PermissionScope,
    config: NativeToolsConfig,
) -> Result<()> {
    match scope {
        PermissionScope::Agent(id) => {
            agents_repo::set_agent_native_tools(conn, id, config).map(|_| ())
        }
        PermissionScope::Chat(id) => chats_repo::set_native_tools(conn, id, &config),
    }
}

/// What the Tools menu and Settings show about the built-in tools.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct NativeToolsStatus {
    /// Turned on in Settings → Native tools.
    pub enabled: bool,
    pub server_id: String,
    pub name: String,
    /// Each tool with its policy from Settings (`Block` = disabled for every chat and agent).
    pub tools: Vec<ToolInfo>,
    /// Where chat workspaces live (shown in Settings).
    pub workspaces_dir: String,
    /// How many folders one chat or agent may be granted.
    #[ts(type = "number")]
    pub max_folders: usize,
    /// Whether `run_command` would run confined on this host, and why not.
    pub sandbox: SandboxStatus,
    /// `run_command` can be offered: a sandbox enforces it, or the user allowed running
    /// commands without one. Native tools must be on as well.
    pub commands_allowed: bool,
}

/// Process-wide native tool service: where workspaces live and what folders may never be
/// granted. Cheap to share; holds no per-run state.
pub struct NativeTools {
    workspaces: PathBuf,
    /// Canonical data root: neither it, anything inside it nor any ancestor may be granted.
    data_root: PathBuf,
    /// Canonical home directory (if known): it and its ancestors may not be granted.
    home: Option<PathBuf>,
    /// Serializes workspace lifecycle operations with filesystem work in that workspace.
    /// Tool calls hold a read lock; deletion and orphan pruning hold the write lock.
    workspace_locks: Mutex<HashMap<ChatId, Arc<RwLock<()>>>>,
    /// Where `run_command` processes run.
    sandbox: Sandbox,
}

impl NativeTools {
    pub fn new(root: &DataRoot) -> Self {
        Self::with_sandbox(root, Sandbox::platform())
    }

    /// With a specific sandbox (tests, or a host that picks the backend itself).
    pub fn with_sandbox(root: &DataRoot, sandbox: Sandbox) -> Self {
        let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        Self {
            workspaces: canonical(&root.workspaces_dir()),
            data_root: canonical(root.path()),
            home: dirs::home_dir().map(|h| canonical(&h)),
            workspace_locks: Mutex::new(HashMap::new()),
            sandbox,
        }
    }

    pub fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }

    /// Runs the sandbox probe now, on its own thread. It starts test processes and waits
    /// for them, so it shouldn't first run inside a synchronous request or on an async
    /// worker; whoever needs it before it finishes waits for the same result. Whether the
    /// sandbox can hold commands to a proxy is left for the first command that would use the
    /// network, or for Settings: many hosts never need to know.
    pub fn warm_sandbox(self: &Arc<Self>) {
        let native = self.clone();
        std::thread::spawn(move || {
            native.sandbox.probe();
        });
        // Beside the probe, not after it: a short CLI run can end before that passes.
        if self.sandbox.leaves_folders() {
            let native = self.clone();
            std::thread::spawn(move || native.sandbox.sweep_checks());
        }
    }

    /// Removes what commands left in chat workspaces when an earlier process was killed while
    /// they ran. Only from `Db::open_root_with`'s `recover`, while this process is alone on the
    /// data root: then no command is using a workspace.
    pub fn sweep_command_leftovers(&self) {
        if !self.sandbox.leaves_folders() {
            return;
        }
        let before = std::time::SystemTime::now();
        self.sandbox
            .sweep_homes(&workspace::command_homes(self), before);
    }

    /// `run_command` may be offered (when native tools are on): a sandbox enforces it on
    /// this host, or this host has none and the user opted in to running commands without
    /// one. Not while a sandbox this host has fails its check, opt-in or not.
    pub fn commands_allowed(&self, settings: &NativeToolsSettings) -> bool {
        match self.sandbox.probe() {
            Probe::Enforced => true,
            Probe::Unavailable { .. } => settings.allow_unsandboxed_commands,
            Probe::Failed { .. } => false,
        }
    }

    /// The user's settings let sandboxed commands use the network: it isn't off, and where
    /// commands could also look up any domain name (Windows), the user allowed that. Whether
    /// this computer's sandbox can hold them to a proxy is `commands_network`'s to say. Never
    /// probes.
    pub fn network_wanted(&self, settings: &NativeToolsSettings) -> bool {
        settings.network != CommandNetwork::Off
            && (settings.allow_name_lookups || !self.sandbox.network_resolves_names())
    }

    /// Sandboxed commands are given a proxy: the settings let them use the network, and the
    /// sandbox can hold them to it. Probes that (blocking) on first use, but only where the
    /// settings leave it to the sandbox.
    pub fn commands_network(&self, settings: &NativeToolsSettings) -> bool {
        self.network_wanted(settings) && self.sandbox.network_available()
    }

    pub(crate) fn data_root(&self) -> &Path {
        &self.data_root
    }

    /// Rewrites commands' git settings with the author Settings saved last (none: the app),
    /// so an identity the user cleared doesn't stay in the file until the next command.
    /// Call it after the settings file is saved. Commands write it again before they start.
    pub fn refresh_git_identity(&self) -> std::io::Result<()> {
        git::refresh(&self.data_root).map(drop)
    }

    pub fn workspaces_dir(&self) -> &Path {
        &self.workspaces
    }

    /// The chat's workspace directory (it may not exist yet).
    pub fn workspace_path(&self, chat_id: ChatId) -> PathBuf {
        self.workspaces.join(chat_id.to_string())
    }

    pub fn status(&self, settings: &NativeToolsSettings) -> NativeToolsStatus {
        NativeToolsStatus {
            enabled: settings.enabled,
            server_id: NATIVE_SERVER_ID.into(),
            name: NATIVE_DISPLAY_NAME.into(),
            tools: TOOLS
                .iter()
                .map(|t| ToolInfo {
                    name: t.name.into(),
                    exposed: t.name.into(),
                    title: Some(t.title.into()),
                    description: Some(t.description.into()),
                    policy: settings.policy(t.name),
                    access: t.access,
                    changed: false,
                })
                .collect(),
            workspaces_dir: self.workspaces.display().to_string(),
            max_folders: MAX_FOLDERS,
            sandbox: self.sandbox.status(),
            commands_allowed: self.commands_allowed(settings),
        }
    }

    /// Validates a folder the user picked and returns it with a unique alias; `existing`
    /// is the scope's current list.
    pub fn validate_grant(&self, path: &Path, existing: &[NativeFolder]) -> Result<NativeFolder> {
        folders::validate_grant(self, path, existing)
    }

    /// Re-validates a scope's folders at run start. A folder that no longer passes is left
    /// out with a notice for the user.
    pub(crate) fn roots_for(&self, config: &NativeToolsConfig) -> (Vec<paths::Root>, Vec<String>) {
        let mut roots = Vec::new();
        let mut notices = Vec::new();
        for f in &config.folders {
            match folders::revalidate(self, f) {
                Ok(path) => roots.push(paths::Root {
                    alias: Some(f.name.clone()),
                    path,
                    writable: f.writable,
                }),
                Err(e) => notices.push(format!(
                    "Folder @{} was left out of native tools for this run: {}.",
                    f.name,
                    match e {
                        crate::Error::InvalidInput(m) => m,
                        e => e.to_string(),
                    }
                )),
            }
        }
        (roots, notices)
    }

    /// The lifecycle lock for one chat workspace. Filesystem work takes a read lock;
    /// deletion takes the write lock, so cleanup cannot remove a workspace while a blocking
    /// tool call is still operating in it.
    pub(crate) fn workspace_lock(&self, chat_id: ChatId) -> Arc<RwLock<()>> {
        self.workspace_locks
            .lock()
            .expect("workspace lock map poisoned")
            .entry(chat_id)
            .or_insert_with(|| Arc::new(RwLock::new(())))
            .clone()
    }

    /// Drops the chat's lock entry once nobody else holds it, so the map only tracks
    /// workspaces with work in flight. Callers drop their own clone first.
    pub(crate) fn release_workspace_lock(&self, chat_id: ChatId) {
        let mut locks = self
            .workspace_locks
            .lock()
            .expect("workspace lock map poisoned");
        if locks
            .get(&chat_id)
            .is_some_and(|l| Arc::strong_count(l) == 1)
        {
            locks.remove(&chat_id);
        }
    }

    /// Opens/creates the workspace as a validated filesystem boundary object. The caller
    /// must hold the chat's lifecycle read lock (`ensure_workspace` does so for standalone
    /// callers; `BuiltinHost` holds one for the whole tool call).
    pub(crate) fn open_workspace(&self, chat_id: ChatId) -> Result<workspace::Workspace> {
        workspace::ensure(self, chat_id)
    }

    /// Creates the chat's workspace (and `inputs/`) if needed. Returns its canonical path.
    pub fn ensure_workspace(&self, chat_id: ChatId) -> Result<PathBuf> {
        let lock = self.workspace_lock(chat_id);
        let opened = {
            let _read = lock.read().expect("workspace lock poisoned");
            self.open_workspace(chat_id).map(|w| w.path().to_path_buf())
        };
        drop(lock);
        self.release_workspace_lock(chat_id);
        opened
    }

    /// Deletes a chat's workspace; best effort.
    pub fn remove_workspace(&self, chat_id: ChatId) {
        workspace::remove(self, chat_id)
    }

    /// Removes workspaces of chats that no longer exist. Only directories named like a chat
    /// id are touched.
    pub fn prune_orphans(&self, live: &HashSet<ChatId>) {
        workspace::prune_orphans(self, live)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::config::resolve_data_root;

    /// A temp data root plus the service over it; the directory is removed on drop.
    pub struct Fixture {
        pub native: NativeTools,
        pub root: DataRoot,
        pub tmp: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.tmp);
        }
    }

    pub fn fixture() -> Fixture {
        let tmp = std::env::temp_dir().join(format!("opengent-native-{}", uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp.join("data"))).unwrap();
        Fixture {
            native: NativeTools::new(&root),
            root,
            tmp: std::fs::canonicalize(&tmp).unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::config::resolve_data_root;
    use crate::sandbox::{Confined, Launch, Probe, SandboxBackend, SandboxPolicy};

    /// The UI keeps a copy of the fallbacks (`policyFallback`); both are pinned to one file.
    #[test]
    fn policy_fallbacks_match_the_ui() {
        let pinned: std::collections::BTreeMap<String, Vec<String>> = serde_json::from_str(
            include_str!("../../../../src/features/native/policy-fallback.json"),
        )
        .unwrap();
        for t in TOOLS.iter() {
            let ours: Vec<String> = policy_fallback(NATIVE_SERVER_ID, t.name)
                .iter()
                .map(|s| s.to_string())
                .collect();
            let theirs = pinned.get(t.name).cloned().unwrap_or_default();
            assert_eq!(ours, theirs, "{}", t.name);
        }
        assert!(pinned.keys().all(|k| def(k).is_some()), "{pinned:?}");
        assert!(policy_fallback("fs", "search_files").is_empty());
    }

    /// Enforces, holds commands to a proxy as told, and may let them look up names.
    struct Backend {
        network: bool,
        resolves: bool,
    }

    impl SandboxBackend for Backend {
        fn name(&self) -> &'static str {
            "test"
        }
        fn probe(&self) -> Probe {
            Probe::Enforced
        }
        fn confine(&self, _: Launch, _: &SandboxPolicy) -> std::result::Result<Confined, String> {
            Err("not in this test".into())
        }
        fn probe_network(&self) -> bool {
            self.network
        }
        fn network_resolves_names(&self) -> bool {
            self.resolves
        }
    }

    /// Where commands can also look up names, network waits for the user's opt-in.
    #[test]
    fn commands_get_network_where_names_resolve_only_after_the_opt_in() {
        let tmp = std::env::temp_dir().join(format!("opengent-native-{}", uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp)).unwrap();
        let native = |network, resolves| {
            NativeTools::with_sandbox(
                &root,
                Sandbox::with_backend(Arc::new(Backend { network, resolves })),
            )
        };
        let off = NativeToolsSettings::default();
        let on = NativeToolsSettings {
            allow_name_lookups: true,
            ..NativeToolsSettings::default()
        };
        for (network, resolves, settings, expected) in [
            (true, false, &off, true),
            (true, true, &off, false),
            (true, true, &on, true),
            (false, false, &on, false),
            (false, true, &on, false),
        ] {
            assert_eq!(
                native(network, resolves).commands_network(settings),
                expected,
                "network {network}, resolves {resolves}, opted in {}",
                settings.allow_name_lookups
            );
        }
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Counts its probes.
    #[derive(Default)]
    struct Counted {
        probes: AtomicUsize,
        network: AtomicUsize,
        resolves: bool,
    }

    impl SandboxBackend for Counted {
        fn name(&self) -> &'static str {
            "test"
        }
        fn probe(&self) -> Probe {
            self.probes.fetch_add(1, Ordering::SeqCst);
            Probe::Enforced
        }
        fn confine(&self, _: Launch, _: &SandboxPolicy) -> std::result::Result<Confined, String> {
            Err("not in this test".into())
        }
        fn probe_network(&self) -> bool {
            self.network.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn network_resolves_names(&self) -> bool {
            self.resolves
        }
    }

    /// Startup and the status leave the network unchecked, and so do commands the settings
    /// give none; the first that may use it has it checked, once (#169).
    #[test]
    fn the_network_is_checked_only_once_something_needs_it() {
        let tmp = std::env::temp_dir().join(format!("opengent-native-{}", uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp)).unwrap();
        let open = |resolves| {
            let backend = Arc::new(Counted {
                resolves,
                ..Counted::default()
            });
            let sandbox = Sandbox::with_backend(backend.clone());
            (backend, Arc::new(NativeTools::with_sandbox(&root, sandbox)))
        };
        let on = NativeToolsSettings {
            allow_name_lookups: true,
            ..NativeToolsSettings::default()
        };

        let (backend, native) = open(true);
        native.warm_sandbox();
        // The warming thread lets go of the service when it's done.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while Arc::strong_count(&native) > 1 {
            assert!(std::time::Instant::now() < deadline, "still warming");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(backend.probes.load(Ordering::SeqCst), 1);
        for (what, settings) in [
            (
                "network off",
                NativeToolsSettings {
                    network: CommandNetwork::Off,
                    ..on.clone()
                },
            ),
            ("not opted in", NativeToolsSettings::default()),
        ] {
            assert!(!native.commands_network(&settings), "{what}");
        }
        let status = native.status(&on).sandbox;
        assert!(status.network_pending && !status.network);
        assert_eq!(backend.network.load(Ordering::SeqCst), 0);

        for _ in 0..2 {
            assert!(native.commands_network(&on));
        }
        let status = native.status(&on).sandbox;
        assert!(status.network && !status.network_pending);
        assert_eq!(backend.network.load(Ordering::SeqCst), 1);

        // Nothing to opt in to where names don't resolve.
        let (backend, native) = open(false);
        assert!(native.commands_network(&NativeToolsSettings::default()));
        assert_eq!(backend.network.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Probes as told.
    struct Fixed(Probe);

    impl SandboxBackend for Fixed {
        fn name(&self) -> &'static str {
            "test"
        }
        fn probe(&self) -> Probe {
            self.0.clone()
        }
        fn confine(&self, _: Launch, _: &SandboxPolicy) -> std::result::Result<Confined, String> {
            Err("not in this test".into())
        }
    }

    /// The unsandboxed opt-in offers commands only where there's no sandbox, never as a
    /// fallback for one that failed its check.
    #[test]
    fn the_opt_in_offers_commands_only_without_a_sandbox() {
        let tmp = std::env::temp_dir().join(format!("opengent-native-{}", uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp)).unwrap();
        let reason = || "test".to_owned();
        let off = NativeToolsSettings::default();
        let on = NativeToolsSettings {
            allow_unsandboxed_commands: true,
            ..NativeToolsSettings::default()
        };
        for (probe, settings, expected) in [
            (Probe::Enforced, &off, true),
            (Probe::Unavailable { reason: reason() }, &off, false),
            (Probe::Unavailable { reason: reason() }, &on, true),
            (Probe::Failed { reason: reason() }, &off, false),
            (Probe::Failed { reason: reason() }, &on, false),
        ] {
            let native = NativeTools::with_sandbox(
                &root,
                Sandbox::with_backend(Arc::new(Fixed(probe.clone()))),
            );
            assert_eq!(
                native.commands_allowed(settings),
                expected,
                "{probe:?}, opted in {}",
                settings.allow_unsandboxed_commands
            );
        }
        let _ = std::fs::remove_dir_all(tmp);
    }
}
