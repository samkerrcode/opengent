//! Where `run_command` processes run: the platform-neutral sandbox abstraction and the
//! process runner every command goes through.
//!
//! A [`SandboxBackend`] reports whether it can enforce anything on this host (`probe`) and,
//! when it can, turns a [`Launch`] into a process tree confined to a [`SandboxPolicy`]
//! (`confine`): either a rewritten launch the runner starts, or a process the backend started
//! itself because its OS API spawns it. [`Sandbox::run`] is the single launch path: it probes,
//! lets an enforcing backend confine the launch, falls back to an unsandboxed launch only when
//! the host has no sandbox ([`Probe::Unavailable`]) and the caller says the user opted in, and
//! hands the result to the runner (`exec`), which owns the timeout, the output capture and the
//! end of the process tree. A host that has a sandbox whose check failed ([`Probe::Failed`])
//! refuses every command, opt-in or not, and is checked again after [`RECHECK_AFTER`].
//!
//! `Sandbox::platform` picks the backend: Seatbelt on macOS (`seatbelt`), a BaseContainer
//! through Microsoft's MXC SDK on Windows (`mxc`, feature `native-sandbox`), otherwise
//! [`NullBackend`] (always `Unavailable`).
//!
//! Network: a command gets none ([`Network::Blocked`]) or, when the backend can confine it
//! to one loopback port (`probe_network`), a [`proxy::Proxy`] of its own
//! ([`Network::Proxy`]) that lets through only what its [`proxy::Gate`] allows
//! ([`network`]'s rules), and only for that command (`peer`). The proxy's environment
//! (`HTTP_PROXY` and the like) is injected into `Launch::env` here, before `confine`, on the
//! same path (a backend that puts a relay in between points them at it). A backend whose proxied commands can also look up names
//! says so (`network_resolves_names`); callers then use its network only after the user's
//! opt-in.
//!
//! Self-contained on purpose: nothing here depends on MCP or the rest of the crate, so the
//! runner builds without the `mcp` feature.

mod exec;
#[cfg(all(windows, feature = "native-sandbox"))]
mod mxc;
pub mod network;
mod output;
mod peer;
pub mod proxy;
#[cfg(target_os = "macos")]
mod seatbelt;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

#[cfg(windows)]
pub(crate) use exec::plain;
pub use exec::{shell_launch, CommandOutcome, Exit, Limits, Pause, ShellDirs};
#[cfg(all(windows, feature = "native-sandbox"))]
pub(crate) use mxc::python_homes;
pub use output::Output;
pub use peer::CommandId;

/// What the confined processes may reach on the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// No rules: the processes use the network like any program the user runs. What an
    /// unsandboxed launch gets; enforcing backends refuse a policy that asks for it.
    Unrestricted,
    /// No network access.
    Blocked,
    /// Only this port on `127.0.0.1`, where the command's [`proxy::Proxy`] listens. Nothing
    /// else: not the host's other loopback services, not the local network. A backend
    /// offers it only once `probe_network` showed it holds. `id` is how the proxy recognises
    /// its command: Seatbelt marks the command's sandbox with it (Windows' backend doesn't
    /// need it). Take both from [`proxy::Proxy::network`].
    Proxy { port: u16, id: CommandId },
}

/// The variables that point programs at a proxy listening at `url`. Both spellings on
/// Unix, where they are different variables (curl reads only lowercase `http_proxy`).
/// `NODE_USE_ENV_PROXY` makes Node's own `fetch` use them (Node 22.21, 24.5 and later).
fn proxy_env(url: &str) -> Vec<(&'static str, String)> {
    let mut vars = vec![
        ("HTTP_PROXY", url.to_owned()),
        ("HTTPS_PROXY", url.to_owned()),
        ("ALL_PROXY", url.to_owned()),
        ("NODE_USE_ENV_PROXY", "1".to_owned()),
    ];
    if cfg!(unix) {
        vars.extend([
            ("http_proxy", url.to_owned()),
            ("https_proxy", url.to_owned()),
            ("all_proxy", url.to_owned()),
        ]);
    }
    vars
}

/// What a confined command may touch, built from the run's workspace and granted folders.
/// Paths are canonical. Defined here, consumed by enforcing backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPolicy {
    /// Readable, not writable (read-only granted folders).
    pub read: Vec<PathBuf>,
    /// Readable and writable (the chat workspace and read-write granted folders).
    pub read_write: Vec<PathBuf>,
    /// Never readable or writable, except where a `read`/`read_write` path lies inside one
    /// (the workspace is inside the app's data root, which is denied).
    pub deny: Vec<PathBuf>,
    /// Read-write folders (the user's granted ones, not the workspace) where git's executable
    /// configuration can't be written: any `.git` entry itself and, in the main git folder
    /// and those of submodules and linked worktrees, `config`, `config.worktree`, `commondir`,
    /// `hooks/` and `info/attributes`, and the folders holding them (so a prepared copy can't
    /// be moved into place). What a command plants there would run unsandboxed at the user's
    /// next `git` command (or the next `git status` their shell prompt or editor runs).
    /// Commits still work. Enforced by Seatbelt (`seatbelt::REPO_METADATA`) by name; by mxc
    /// (`mxc::repos`) for the repositories found there when each command starts, with what a
    /// command creates in place of a missing entry moved aside after it.
    pub guard_repos: Vec<PathBuf>,
    pub network: Network,
    /// Ports on this computer the command may connect to directly, besides its proxy (the
    /// user's `localhost` entries: database clients and the like don't use a proxy). Only
    /// with [`Network::Proxy`]; backends ignore it otherwise. Windows' backend can't open
    /// them without opening every loopback port, so there they're reached through the proxy
    /// only.
    pub local_ports: Vec<u16>,
}

impl SandboxPolicy {
    /// The policy for one run: `folders` are `(path, writable)` pairs. No network.
    pub fn for_run(
        workspace: &Path,
        folders: impl IntoIterator<Item = (PathBuf, bool)>,
        deny: Vec<PathBuf>,
    ) -> Self {
        let mut read = Vec::new();
        let mut read_write = vec![workspace.to_path_buf()];
        let mut guard_repos = Vec::new();
        for (path, writable) in folders {
            if writable {
                guard_repos.push(path.clone());
                read_write.push(path);
            } else {
                read.push(path);
            }
        }
        Self {
            read,
            read_write,
            deny,
            guard_repos,
            network: Network::Blocked,
            local_ports: Vec::new(),
        }
    }
}

/// Whether a backend can enforce a policy on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Enforced,
    /// This host has no sandbox (the OS lacks it, or this build has no backend): commands
    /// run only unsandboxed, after the user opts in. Why not, worded for the user.
    Unavailable {
        reason: String,
    },
    /// This host has a sandbox, but checking it failed, perhaps only for now (a test
    /// command timed out on a busy machine). Commands are refused, opt-in or not: the
    /// opt-in is for hosts without a sandbox, not a fallback when one is expected. Checked
    /// again after [`RECHECK_AFTER`]. Why, worded for the user.
    Failed {
        reason: String,
    },
}

/// How long a failed probe ([`Probe::Failed`]) stands before it's run again. The recheck
/// runs in the background on the first use after that; until it's done, commands are still
/// refused.
pub const RECHECK_AFTER: Duration = Duration::from_secs(60);

/// One process to start: the program, its arguments, working directory and complete
/// environment (nothing else is inherited).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: BTreeMap<OsString, OsString>,
}

/// A platform's enforcement mechanism.
pub trait SandboxBackend: Send + Sync {
    /// Short name shown in Settings, e.g. `seatbelt`.
    fn name(&self) -> &'static str;
    /// Whether enforcement works on this host. Called once per [`Sandbox`] and cached, except
    /// a [`Probe::Failed`], which is called again after [`RECHECK_AFTER`].
    fn probe(&self) -> Probe;
    /// Confines `launch` to `policy`. Only called after `probe` returned `Enforced`, on a
    /// thread that may block; an `Err` refuses the command rather than running it unconfined.
    fn confine(&self, launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String>;
    /// Whether this backend can confine a command's network to one loopback port
    /// ([`Network::Proxy`]) on this host. Only called after `probe` returned `Enforced`, on a
    /// thread that may block, and only once something needs the answer (it can take seconds);
    /// cached. Without it, commands get no network.
    fn probe_network(&self) -> bool {
        false
    }
    /// Ends what the backend keeps ready between commands: the process is about to exit. May
    /// block briefly.
    fn shutdown(&self) {}
    /// Whether a proxied command can also look up any domain name through the system's
    /// resolver, which this backend can't prevent (and a lookup can carry data out). Such a
    /// backend's network is used only after the user's opt-in.
    fn network_resolves_names(&self) -> bool {
        false
    }
    /// The Python a command under `policy` gets as `python` (`None`: under one that grants no
    /// folders). `None` where the backend doesn't choose one. Only called after `probe`
    /// returned `Enforced`. Reads folders, starts nothing.
    fn python(&self, _policy: Option<&SandboxPolicy>) -> Option<CommandPython> {
        None
    }
    /// Whether a killed app can leave folders behind that `sweep_homes` and `sweep_checks`
    /// remove. Without it, callers skip both, and the work of finding the homes.
    fn leaves_folders(&self) -> bool {
        false
    }
    /// Removes what commands left in `homes` when their app was killed before it could. Only
    /// for home folders no command was using at `before`, and only what's older than that.
    fn sweep_homes(&self, _homes: &[PathBuf], _before: SystemTime) {}
    /// Removes the test folders of `probe` and `probe_network` calls whose process ended
    /// before they did.
    fn sweep_checks(&self) {}
}

/// A confined command, ready for the runner.
pub enum Confined {
    /// A launch (rewritten by the backend) that the runner starts as its own process tree.
    Launch(Launch),
    /// A process tree the backend already started.
    Started(Box<dyn Started>),
}

/// A running process tree a backend started. Dropping it kills every process in it.
pub trait Started: Send {
    /// The tree's stdout and stderr, taken once. Its stdin is already closed.
    fn take_output(&mut self) -> Vec<Output>;
    /// The command's own process's exit code once it has exited. Never blocks.
    fn try_wait(&mut self) -> std::io::Result<Option<i32>>;
    /// Kills every process in the tree. May block until they're gone.
    fn kill(&mut self);
    /// Called once the tree is gone (after `kill`), cancelled or not: whatever the backend
    /// checks after a command, and notes on what it found for the model. May block.
    fn finish(&mut self) -> Vec<String> {
        Vec::new()
    }
}

/// The backend of a build with no enforcement for this platform: always `Unavailable`.
pub struct NullBackend;

impl NullBackend {
    fn reason() -> &'static str {
        if cfg!(windows) {
            "this build has no Windows sandbox backend"
        } else {
            "this build has no sandbox backend for this platform"
        }
    }
}

impl SandboxBackend for NullBackend {
    fn name(&self) -> &'static str {
        "none"
    }

    fn probe(&self) -> Probe {
        Probe::Unavailable {
            reason: Self::reason().into(),
        }
    }

    fn confine(&self, _launch: Launch, _policy: &SandboxPolicy) -> Result<Confined, String> {
        Err("no sandbox is available".into())
    }
}

/// The Python sandboxed commands get as `python` on Windows (#308), where it can be another
/// than the user's own: one packaged in the Microsoft Store can't run in the sandbox. Versions
/// are the `N` of Python 3.N.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct CommandPython {
    /// Commands get one.
    pub found: bool,
    /// Its version, if its folder's name tells.
    pub minor: Option<u32>,
    /// The user's `PATH` leads to it, so installing a newer one doesn't replace it.
    pub on_path: bool,
    /// The newest Microsoft Store Python, if it's newer than the one commands get, or they
    /// get none.
    pub store_minor: Option<u32>,
}

/// What Settings and the Tools menu show about command sandboxing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct SandboxStatus {
    /// The backend's short name (`none` when this build has none for the platform).
    pub backend: String,
    /// Commands run confined. When false (and not `failed`), they can only run
    /// unsandboxed, after the user opts in.
    pub enforced: bool,
    /// This computer has a sandbox, but its check failed: commands are refused, even with
    /// the opt-in, until a later check passes (it's retried in the background).
    pub failed: bool,
    /// Why enforcement is unavailable or failed; `None` when enforced.
    pub reason: Option<String>,
    /// Commands can be given network access to allowed domains through a proxy (the
    /// sandbox lets them reach the proxy and nothing else). False when not enforced, and
    /// until that has been checked (`network_pending`).
    pub network: bool,
    /// The sandbox is enforced, but whether it can hold commands to a proxy hasn't been
    /// checked yet: that waits until a command or Settings needs to know. No command has
    /// network before the check has passed.
    pub network_pending: bool,
    /// With `network` (or while that is pending), commands can also look up any domain name
    /// (Windows), so network is used only once the user allows that
    /// (`NativeToolsSettings::allow_name_lookups`).
    pub network_resolves_names: bool,
    /// The Python commands get, where the sandbox decides that (Windows, when enforced).
    pub python: Option<CommandPython>,
}

/// A finished command and whether it ran confined.
#[derive(Debug, Clone)]
pub struct Ran {
    pub outcome: CommandOutcome,
    pub enforced: bool,
}

/// The process-wide sandbox: a backend and its cached probe.
pub struct Sandbox {
    backend: Arc<dyn SandboxBackend>,
    /// `None` until the first probe, which holds the lock while it runs so every caller
    /// waits for the same result. Shared with a background recheck.
    probe: Arc<Mutex<Option<Checked>>>,
    recheck_after: Duration,
    /// Unset until something needs the network (`network_available`).
    network: OnceLock<bool>,
}

/// A probe's result and when it was taken.
struct Checked {
    probe: Probe,
    at: Instant,
    /// A background recheck of a failed probe is running.
    rechecking: bool,
}

impl Checked {
    fn new(probe: Probe) -> Self {
        Self {
            probe,
            at: Instant::now(),
            rechecking: false,
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `backend`'s probe and logs the outcome.
fn run_probe(backend: &dyn SandboxBackend) -> Probe {
    let probe = backend.probe();
    match &probe {
        Probe::Enforced => tracing::info!(backend = backend.name(), "command sandbox enforced"),
        Probe::Unavailable { reason } => {
            tracing::warn!(backend = backend.name(), %reason, "command sandbox unavailable")
        }
        Probe::Failed { reason } => tracing::warn!(
            backend = backend.name(),
            %reason,
            "command sandbox check failed; commands are refused until it passes"
        ),
    }
    probe
}

impl Sandbox {
    /// The backend for this platform and build.
    pub fn platform() -> Self {
        #[cfg(target_os = "macos")]
        let backend: Arc<dyn SandboxBackend> = Arc::new(seatbelt::Seatbelt);
        #[cfg(all(windows, feature = "native-sandbox"))]
        let backend: Arc<dyn SandboxBackend> = Arc::new(mxc::Mxc);
        #[cfg(not(any(target_os = "macos", all(windows, feature = "native-sandbox"))))]
        let backend: Arc<dyn SandboxBackend> = Arc::new(NullBackend);
        Self::with_backend(backend)
    }

    pub fn with_backend(backend: Arc<dyn SandboxBackend>) -> Self {
        Self::with_recheck(backend, RECHECK_AFTER)
    }

    fn with_recheck(backend: Arc<dyn SandboxBackend>, recheck_after: Duration) -> Self {
        Self {
            backend,
            probe: Arc::new(Mutex::new(None)),
            recheck_after,
            network: OnceLock::new(),
        }
    }

    /// The backend's probe, run on first use (it may start test processes; callers wait for
    /// it) and cached. A failed probe older than [`RECHECK_AFTER`] is run again on a thread
    /// of its own: this call, and any before it finishes, still get the failure.
    pub fn probe(&self) -> Probe {
        let mut state = lock(&self.probe);
        let Some(checked) = state.as_mut() else {
            let probe = run_probe(&*self.backend);
            *state = Some(Checked::new(probe.clone()));
            return probe;
        };
        if matches!(checked.probe, Probe::Failed { .. })
            && !checked.rechecking
            && checked.at.elapsed() >= self.recheck_after
        {
            checked.rechecking = true;
            let backend = self.backend.clone();
            let shared = self.probe.clone();
            let spawned = std::thread::Builder::new()
                .name("sandbox-recheck".into())
                .spawn(move || {
                    // A probe that panics counts as one more failure, so `rechecking` is
                    // cleared and the next recheck still comes.
                    let probe = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_probe(&*backend)
                    }))
                    .unwrap_or_else(|_| Probe::Failed {
                        reason: "the sandbox check crashed".into(),
                    });
                    *lock(&shared) = Some(Checked::new(probe));
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "the sandbox recheck couldn't start");
                checked.rechecking = false;
                checked.at = Instant::now();
            }
        }
        checked.probe.clone()
    }

    pub fn enforced(&self) -> bool {
        self.probe() == Probe::Enforced
    }

    /// Whether enforced commands can be given a proxy ([`Network::Proxy`]). Probed on first
    /// use (blocking: it may start test processes; callers wait for the same result) and
    /// cached. Call it only for a command that would use the network, or to show the user
    /// whether commands can: `network_checked` tells what is known without probing.
    pub fn network_available(&self) -> bool {
        self.enforced()
            && *self.network.get_or_init(|| {
                let ok = self.backend.probe_network();
                if !ok {
                    tracing::warn!(
                        backend = self.backend.name(),
                        "command network can't be confined to a proxy; commands get no network"
                    );
                }
                ok
            })
    }

    /// What `network_available` found, or `None` while nothing has needed it: then nobody
    /// knows, and it must not be taken for a yes. Never probes the network.
    pub fn network_checked(&self) -> Option<bool> {
        self.network.get().copied()
    }

    /// See [`SandboxBackend::shutdown`]. For a host that is ending cleanly.
    pub fn shutdown(&self) {
        self.backend.shutdown();
    }

    /// Whether a proxied command can also look up any domain name (see
    /// [`SandboxBackend::network_resolves_names`]). Only meaningful with network.
    pub fn network_resolves_names(&self) -> bool {
        self.backend.network_resolves_names()
    }

    /// See [`SandboxBackend::leaves_folders`].
    pub fn leaves_folders(&self) -> bool {
        self.backend.leaves_folders()
    }

    /// See [`SandboxBackend::sweep_homes`].
    pub fn sweep_homes(&self, homes: &[PathBuf], before: SystemTime) {
        self.backend.sweep_homes(homes, before);
    }

    /// See [`SandboxBackend::sweep_checks`].
    pub fn sweep_checks(&self) {
        self.backend.sweep_checks();
    }

    /// The sandbox as far as it has been checked. Probes the sandbox itself on first use,
    /// never its network, which is reported as pending until `network_available` was called.
    pub fn status(&self) -> SandboxStatus {
        let probe = self.probe();
        let failed = matches!(probe, Probe::Failed { .. });
        let reason = match probe {
            Probe::Enforced => None,
            Probe::Unavailable { reason } | Probe::Failed { reason } => Some(reason),
        };
        let enforced = reason.is_none();
        let checked = self.network_checked();
        let network = enforced && checked == Some(true);
        let network_pending = enforced && checked.is_none();
        SandboxStatus {
            backend: self.backend.name().into(),
            enforced,
            failed,
            reason,
            network,
            network_pending,
            network_resolves_names: (network || network_pending) && self.network_resolves_names(),
            python: self.python(None),
        }
    }

    /// See [`SandboxBackend::python`]. `None` when commands aren't confined.
    pub fn python(&self, policy: Option<&SandboxPolicy>) -> Option<CommandPython> {
        self.enforced()
            .then(|| self.backend.python(policy))
            .flatten()
    }

    /// The launch path every command takes. An enforcing backend confines `launch`; on a
    /// host without a sandbox it runs unconfined only when `allow_unsandboxed` (the user's
    /// opt-in), and is refused when not; on a host whose sandbox failed its check it's
    /// refused, opt-in or not. A [`Network::Proxy`] policy adds the proxy's environment, and is
    /// refused where it can't be enforced. `Err` texts are tool errors for the model.
    pub async fn run(
        &self,
        mut launch: Launch,
        policy: &SandboxPolicy,
        allow_unsandboxed: bool,
        limits: Limits,
        cancel: &CancellationToken,
    ) -> Result<Ran, String> {
        let (confined, enforced) = match self.probe() {
            Probe::Enforced => {
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                if let Network::Proxy { port, .. } = policy.network {
                    if !self.network_available() {
                        return Err("network access can't be confined on this computer; the \
                                    command was not run"
                            .into());
                    }
                    for (name, value) in proxy_env(&format!("http://127.0.0.1:{port}")) {
                        launch.env.insert(name.into(), value.into());
                    }
                }
                // Confining may block: a backend may check the request with the OS, or start
                // the process itself.
                let backend = self.backend.clone();
                let policy = policy.clone();
                let confined =
                    tokio::task::spawn_blocking(move || backend.confine(launch, &policy))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                        .map_err(|e| {
                            format!("the command couldn't be sandboxed ({e}); it was not run")
                        })?;
                (confined, true)
            }
            // Unsandboxed, nothing can hold a command to a proxy: no proxy variables either.
            Probe::Unavailable { .. } if allow_unsandboxed => (Confined::Launch(launch), false),
            Probe::Unavailable { reason } => {
                return Err(format!(
                    "commands are off: no sandbox is available ({reason}) and running \
                     commands without one isn't turned on"
                ))
            }
            Probe::Failed { reason } => {
                return Err(format!(
                    "the command was not run: this computer's sandbox couldn't be checked \
                     ({reason}), and commands never run without it here. It's checked again \
                     in the background, at most once a minute; try again later"
                ))
            }
        };
        let outcome = exec::run(confined, limits, cancel).await?;
        Ok(Ran { outcome, enforced })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    #[test]
    fn null_backend_is_unavailable_with_a_reason() {
        let sandbox = Sandbox::with_backend(Arc::new(NullBackend));
        let status = sandbox.status();
        assert!(!status.enforced);
        assert_eq!(status.backend, "none");
        let reason = status.reason.expect("a reason");
        assert!(reason.contains("sandbox backend"), "{reason}");
        assert!(!sandbox.enforced());
    }

    #[test]
    fn policy_splits_folders_by_access() {
        let p = SandboxPolicy::for_run(
            Path::new("/ws"),
            [("/ro".into(), false), ("/rw".into(), true)],
            vec!["/data".into()],
        );
        assert_eq!(p.read, vec![PathBuf::from("/ro")]);
        assert_eq!(
            p.read_write,
            vec![PathBuf::from("/ws"), PathBuf::from("/rw")]
        );
        assert_eq!(p.deny, vec![PathBuf::from("/data")]);
        assert_eq!(
            p.guard_repos,
            vec![PathBuf::from("/rw")],
            "not the workspace"
        );
        assert_eq!(p.network, Network::Blocked);
    }

    /// Records what it was asked to confine; enforcement is "rewrite the command".
    struct Recording {
        seen: Mutex<Option<SandboxPolicy>>,
        fail: bool,
    }

    impl SandboxBackend for Recording {
        fn name(&self) -> &'static str {
            "test"
        }
        fn probe(&self) -> Probe {
            Probe::Enforced
        }
        fn confine(&self, _launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String> {
            *self.seen.lock().unwrap() = Some(policy.clone());
            if self.fail {
                return Err("profile rejected".into());
            }
            Ok(Confined::Launch(test_launch("echo confined")))
        }
    }

    /// A quick shell command (`bash`, or `cmd.exe` on Windows: see [`exec::quick_launch`]).
    /// These tests check the launch path's policy, not the shell.
    fn test_launch(command: &str) -> Launch {
        let dir = std::env::temp_dir();
        exec::quick_launch(
            command,
            &ShellDirs {
                cwd: dir.clone(),
                home: dir.clone(),
                tmp: dir,
            },
        )
    }

    fn limits() -> Limits {
        Limits {
            // Far beyond a cold shell start on a busy CI runner; free when it's quick.
            timeout: Duration::from_secs(120),
            max_output: 10_000,
            pause: None,
        }
    }

    #[tokio::test]
    async fn the_launch_path_enforces_or_needs_the_opt_in() {
        let policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let cancel = CancellationToken::new();
        let echo = "echo plain";

        let null = Sandbox::with_backend(Arc::new(NullBackend));
        let e = null
            .run(test_launch(echo), &policy, false, limits(), &cancel)
            .await
            .unwrap_err();
        assert!(e.contains("commands are off"), "{e}");
        let ran = null
            .run(test_launch(echo), &policy, true, limits(), &cancel)
            .await
            .unwrap();
        assert!(!ran.enforced);
        assert_eq!(ran.outcome.output.trim(), "plain");

        let backend = Arc::new(Recording {
            seen: Mutex::new(None),
            fail: false,
        });
        let enforced = Sandbox::with_backend(backend.clone());
        assert!(enforced.status().enforced && enforced.status().reason.is_none());
        // Enforced runs never need the opt-in, and the backend got the policy.
        let ran = enforced
            .run(test_launch(echo), &policy, false, limits(), &cancel)
            .await
            .unwrap();
        assert!(ran.enforced);
        assert_eq!(ran.outcome.output.trim(), "confined");
        assert_eq!(backend.seen.lock().unwrap().as_ref(), Some(&policy));

        // A backend that can't confine refuses the command instead of running it unconfined.
        let failing = Sandbox::with_backend(Arc::new(Recording {
            seen: Mutex::new(None),
            fail: true,
        }));
        let e = failing
            .run(test_launch(echo), &policy, true, limits(), &cancel)
            .await
            .unwrap_err();
        assert!(e.contains("not run"), "{e}");
    }

    /// A host that has a sandbox whose check fails `failures` times, then passes. Counts its
    /// probes and confines.
    struct Flaky {
        failures: usize,
        probes: Mutex<usize>,
        confined: Mutex<usize>,
    }

    impl Flaky {
        fn new(failures: usize) -> Self {
            Self {
                failures,
                probes: Mutex::new(0),
                confined: Mutex::new(0),
            }
        }
    }

    impl SandboxBackend for Flaky {
        fn name(&self) -> &'static str {
            "flaky"
        }
        fn probe(&self) -> Probe {
            let mut probes = self.probes.lock().unwrap();
            *probes += 1;
            if *probes <= self.failures {
                Probe::Failed {
                    reason: "a test command timed out".into(),
                }
            } else {
                Probe::Enforced
            }
        }
        fn confine(&self, _launch: Launch, _policy: &SandboxPolicy) -> Result<Confined, String> {
            *self.confined.lock().unwrap() += 1;
            Ok(Confined::Launch(test_launch("echo confined")))
        }
    }

    fn wait_for(sandbox: &Sandbox, want: &Probe) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while sandbox.probe() != *want {
            assert!(std::time::Instant::now() < deadline, "no recheck");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[tokio::test]
    async fn a_failed_check_refuses_commands_even_with_the_opt_in() {
        let policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let cancel = CancellationToken::new();
        let echo = "echo plain";
        let backend = Arc::new(Flaky::new(1));
        let sandbox = Sandbox::with_backend(backend.clone());

        let status = sandbox.status();
        assert!(!status.enforced && status.failed && !status.network);
        assert!(status.reason.unwrap().contains("timed out"));
        // The opt-in is for hosts without a sandbox: nothing runs, confined or not.
        let e = sandbox
            .run(test_launch(echo), &policy, true, limits(), &cancel)
            .await
            .unwrap_err();
        assert!(e.contains("not run") && e.contains("timed out"), "{e}");
        assert_eq!(*backend.confined.lock().unwrap(), 0);
        // Not checked again before its time.
        assert!(matches!(sandbox.probe(), Probe::Failed { .. }));
        assert_eq!(*backend.probes.lock().unwrap(), 1);

        // A host without a sandbox isn't `failed`.
        let null = Sandbox::with_backend(Arc::new(NullBackend));
        assert!(!null.status().failed);
    }

    #[tokio::test]
    async fn a_failed_check_is_retried_and_a_pass_is_kept() {
        let policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let cancel = CancellationToken::new();
        let echo = "echo plain";
        let backend = Arc::new(Flaky::new(2));
        let sandbox = Sandbox::with_recheck(backend.clone(), Duration::ZERO);

        assert!(matches!(sandbox.probe(), Probe::Failed { .. }));
        // Rechecked in the background: it fails once more, then passes.
        wait_for(&sandbox, &Probe::Enforced);
        assert_eq!(*backend.probes.lock().unwrap(), 3);
        let ran = sandbox
            .run(test_launch(echo), &policy, false, limits(), &cancel)
            .await
            .unwrap();
        assert!(ran.enforced);
        assert_eq!(ran.outcome.output.trim(), "confined");
        // A pass stands: no more probes.
        assert!(sandbox.status().enforced);
        assert_eq!(*backend.probes.lock().unwrap(), 3);
    }

    /// Fails its check, then panics in the recheck, then passes.
    struct Panicky(Mutex<usize>);

    impl SandboxBackend for Panicky {
        fn name(&self) -> &'static str {
            "panicky"
        }
        fn probe(&self) -> Probe {
            let n = {
                let mut probes = self.0.lock().unwrap();
                *probes += 1;
                *probes
            };
            match n {
                1 => Probe::Failed {
                    reason: "a test command timed out".into(),
                },
                2 => panic!("the check blew up"),
                _ => Probe::Enforced,
            }
        }
        fn confine(&self, _launch: Launch, _policy: &SandboxPolicy) -> Result<Confined, String> {
            Err("not in this test".into())
        }
    }

    /// A recheck that panics is one more failure: the state isn't stuck rechecking, and the
    /// next recheck can pass.
    #[test]
    fn a_panicking_recheck_is_retried() {
        let backend = Arc::new(Panicky(Mutex::new(0)));
        let sandbox = Sandbox::with_recheck(backend.clone(), Duration::ZERO);
        assert!(matches!(sandbox.probe(), Probe::Failed { .. }));
        wait_for(&sandbox, &Probe::Enforced);
        assert_eq!(*backend.0.lock().unwrap(), 3);
    }

    /// Records the launch it was asked to confine; can or can't hold a command to a proxy,
    /// and may let it look up names.
    struct Networked {
        network: bool,
        resolves: bool,
        seen: Mutex<Option<Launch>>,
    }

    impl Networked {
        fn new(network: bool) -> Self {
            Self {
                network,
                resolves: false,
                seen: Mutex::new(None),
            }
        }
    }

    impl SandboxBackend for Networked {
        fn name(&self) -> &'static str {
            "test"
        }
        fn probe(&self) -> Probe {
            Probe::Enforced
        }
        fn probe_network(&self) -> bool {
            self.network
        }
        fn network_resolves_names(&self) -> bool {
            self.resolves
        }
        fn confine(&self, launch: Launch, _policy: &SandboxPolicy) -> Result<Confined, String> {
            *self.seen.lock().unwrap() = Some(launch);
            Ok(Confined::Launch(test_launch("echo confined")))
        }
    }

    /// Its network check says when it starts, then waits to be let go on.
    struct SlowNetwork {
        checks: AtomicUsize,
        started: std::sync::mpsc::Sender<()>,
        go_on: Mutex<std::sync::mpsc::Receiver<()>>,
        result: bool,
    }

    impl SandboxBackend for SlowNetwork {
        fn name(&self) -> &'static str {
            "test"
        }
        fn probe(&self) -> Probe {
            Probe::Enforced
        }
        fn probe_network(&self) -> bool {
            self.checks.fetch_add(1, Ordering::SeqCst);
            self.started.send(()).unwrap();
            self.go_on.lock().unwrap().recv().unwrap();
            self.result
        }
        fn confine(&self, _: Launch, _: &SandboxPolicy) -> Result<Confined, String> {
            Err("not in this test".into())
        }
    }

    /// Commands and Settings may need the network at once: they share one check, and the
    /// status doesn't wait for it but says it's pending.
    #[test]
    fn callers_share_one_network_check_and_the_status_does_not_wait() {
        for result in [true, false] {
            let (started, has_started) = std::sync::mpsc::channel();
            let (go_on, wait) = std::sync::mpsc::channel();
            let backend = Arc::new(SlowNetwork {
                checks: AtomicUsize::new(0),
                started,
                go_on: Mutex::new(wait),
                result,
            });
            let sandbox = Sandbox::with_backend(backend.clone());
            std::thread::scope(|s| {
                let callers = [(); 2].map(|()| s.spawn(|| sandbox.network_available()));
                has_started.recv().unwrap();
                let status = sandbox.status();
                // Let go before asserting: a panic here would wait for the callers forever.
                go_on.send(()).unwrap();
                // Lets a second check, if there is one, end as well.
                drop(go_on);
                assert!(status.network_pending && !status.network);
                for caller in callers {
                    assert_eq!(caller.join().unwrap(), result);
                }
            });
            assert_eq!(backend.checks.load(Ordering::SeqCst), 1);
            let status = sandbox.status();
            assert!(!status.network_pending && status.network == result);
        }
    }

    #[tokio::test]
    async fn a_proxy_is_given_only_where_it_can_be_enforced() {
        let mut policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let cancel = CancellationToken::new();
        let echo = "echo plain";
        let var = |launch: &Launch, name: &str| {
            launch
                .env
                .get(std::ffi::OsStr::new(name))
                .map(|v| v.to_string_lossy().into_owned())
        };

        // Blocked: no proxy variables.
        let backend = Arc::new(Networked::new(true));
        let sandbox = Sandbox::with_backend(backend.clone());
        assert!(sandbox.network_available() && sandbox.status().network);
        sandbox
            .run(test_launch(echo), &policy, false, limits(), &cancel)
            .await
            .unwrap();
        let seen = backend.seen.lock().unwrap().take().unwrap();
        assert_eq!(var(&seen, "HTTPS_PROXY"), None);

        // Proxied: the variables point at the proxy's port.
        policy.network = Network::Proxy {
            port: 4567,
            id: CommandId::new(),
        };
        sandbox
            .run(test_launch(echo), &policy, false, limits(), &cancel)
            .await
            .unwrap();
        let seen = backend.seen.lock().unwrap().take().unwrap();
        let url = Some("http://127.0.0.1:4567".to_owned());
        assert_eq!(var(&seen, "HTTPS_PROXY"), url);
        assert_eq!(var(&seen, "HTTP_PROXY"), url);
        assert_eq!(var(&seen, "NODE_USE_ENV_PROXY").as_deref(), Some("1"));
        if cfg!(unix) {
            assert_eq!(var(&seen, "https_proxy"), url);
        }

        assert!(!sandbox.status().network_resolves_names);

        // A backend whose commands can also look up names says so, only with network.
        for (network, shown) in [(true, true), (false, false)] {
            let sandbox = Sandbox::with_backend(Arc::new(Networked {
                resolves: true,
                ..Networked::new(network)
            }));
            // Until that's checked, the limit is shown but the network isn't there.
            let pending = sandbox.status();
            assert!(pending.network_resolves_names && !pending.network);
            assert_eq!(sandbox.network_available(), network);
            assert_eq!(sandbox.status().network_resolves_names, shown);
        }

        // A backend that can't hold a command to the proxy refuses it.
        let backend = Arc::new(Networked::new(false));
        let sandbox = Sandbox::with_backend(backend.clone());
        let status = sandbox.status();
        assert!(status.enforced && status.network_pending && !status.network);
        // Nobody asked before this command: it is refused by its own check.
        let e = sandbox
            .run(test_launch(echo), &policy, false, limits(), &cancel)
            .await
            .unwrap_err();
        assert!(e.contains("not run"), "{e}");
        assert!(backend.seen.lock().unwrap().is_none());
        assert_eq!(sandbox.network_checked(), Some(false));
        assert!(!sandbox.status().network_pending);

        // Unsandboxed runs get no proxy variables (nothing would hold the command to it).
        let null = Sandbox::with_backend(Arc::new(NullBackend));
        assert!(!null.network_available());
        assert!(!null.status().network && !null.status().network_pending);
        let ran = null
            .run(
                test_launch(if cfg!(windows) {
                    "if defined HTTPS_PROXY (echo [%HTTPS_PROXY%]) else (echo [])"
                } else {
                    "echo \"[$HTTPS_PROXY]\""
                }),
                &policy,
                true,
                limits(),
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(ran.outcome.output.trim(), "[]");
    }

    /// Starts the process itself, as an SDK does: plain pipes, no tree wrapper.
    struct SelfStarting;

    struct Child(std::process::Child);

    impl Started for Child {
        #[cfg(unix)]
        fn take_output(&mut self) -> Vec<Output> {
            let stdout = self.0.stdout.take().map(Output::from);
            let stderr = self.0.stderr.take().map(Output::from);
            stdout.into_iter().chain(stderr).collect()
        }
        #[cfg(windows)]
        fn take_output(&mut self) -> Vec<Output> {
            let stdout = self.0.stdout.take().map(|s| Box::new(s) as Output);
            let stderr = self.0.stderr.take().map(|s| Box::new(s) as Output);
            stdout.into_iter().chain(stderr).collect()
        }
        fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
            Ok(self.0.try_wait()?.map(|s| s.code().unwrap_or(-1)))
        }
        fn kill(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            self.kill();
        }
    }

    impl SandboxBackend for SelfStarting {
        fn name(&self) -> &'static str {
            "self-starting"
        }
        fn probe(&self) -> Probe {
            Probe::Enforced
        }
        fn confine(&self, launch: Launch, _policy: &SandboxPolicy) -> Result<Confined, String> {
            let child = std::process::Command::new(&launch.program)
                .args(&launch.args)
                .current_dir(&launch.cwd)
                .env_clear()
                .envs(&launch.env)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
            Ok(Confined::Started(Box::new(Child(child))))
        }
    }

    /// A started tree with no process: it runs until cancelled, or its status can't be read
    /// (`fail`); once it's gone, the backend has a note.
    struct Noted {
        fail: bool,
    }

    impl Started for Noted {
        fn take_output(&mut self) -> Vec<Output> {
            Vec::new()
        }
        fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
            if self.fail {
                Err(std::io::Error::other("status unreadable"))
            } else {
                Ok(None)
            }
        }
        fn kill(&mut self) {}
        fn finish(&mut self) -> Vec<String> {
            vec!["Moved aside: commondir".into()]
        }
    }

    struct Noting {
        fail: bool,
    }

    impl SandboxBackend for Noting {
        fn name(&self) -> &'static str {
            "noting"
        }
        fn probe(&self) -> Probe {
            Probe::Enforced
        }
        fn confine(&self, _launch: Launch, _policy: &SandboxPolicy) -> Result<Confined, String> {
            Ok(Confined::Started(Box::new(Noted { fail: self.fail })))
        }
    }

    #[tokio::test]
    async fn the_backends_notes_survive_a_cancel_and_an_unreadable_status() {
        let policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c.cancel();
        });
        let e = Sandbox::with_backend(Arc::new(Noting { fail: false }))
            .run(test_launch("x"), &policy, false, limits(), &cancel)
            .await
            .unwrap_err();
        assert_eq!(e, "cancelled\n[Moved aside: commondir]");

        let e = Sandbox::with_backend(Arc::new(Noting { fail: true }))
            .run(
                test_launch("x"),
                &policy,
                false,
                limits(),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(
            e.starts_with("the command's status couldn't be read")
                && e.ends_with("\n[Moved aside: commondir]"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn a_backend_started_process_is_run_to_its_end_or_cancelled() {
        let policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let sandbox = Sandbox::with_backend(Arc::new(SelfStarting));
        let both = if cfg!(windows) {
            "echo out& echo err 1>&2& exit 3"
        } else {
            "echo out; echo err >&2; exit 3"
        };
        let cancel = CancellationToken::new();
        let ran = sandbox
            .run(test_launch(both), &policy, false, limits(), &cancel)
            .await
            .unwrap();
        assert!(ran.enforced);
        let out = &ran.outcome;
        assert_eq!(out.exit, Exit::Code(3), "{}", out.output);
        // stdout and stderr arrive on their own pipes and are merged.
        assert!(
            out.output.contains("out") && out.output.contains("err"),
            "{}",
            out.output
        );
        assert!(!out.incomplete);

        // On Windows a loop inside `cmd.exe` itself: this backend kills only its own process,
        // so a child such as `ping` would be left behind.
        let sleep = if cfg!(windows) {
            "for /l %i in (0,0,1) do @rem"
        } else {
            "sleep 30"
        };
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            c.cancel();
        });
        let started = std::time::Instant::now();
        let e = sandbox
            .run(test_launch(sleep), &policy, false, limits(), &cancel)
            .await
            .unwrap_err();
        assert_eq!(e, "cancelled");
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
