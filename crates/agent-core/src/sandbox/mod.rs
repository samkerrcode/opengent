//! Where `run_command` processes run: the platform-neutral sandbox abstraction and the
//! process runner every command goes through.
//!
//! A [`SandboxBackend`] reports whether it can enforce anything on this host (`probe`) and,
//! when it can, turns a [`Launch`] into a process tree confined to a [`SandboxPolicy`]
//! (`confine`): either a rewritten launch the runner starts, or a process the backend started
//! itself because its OS API spawns it. [`Sandbox::run`] is the single launch path: it probes,
//! lets an enforcing backend confine the launch, falls back to an unsandboxed launch only when
//! the caller says the user opted in, and hands the result to the runner (`exec`), which owns
//! the timeout, the output capture and the end of the process tree.
//!
//! `Sandbox::platform` picks the backend: Seatbelt on macOS (`seatbelt`), a BaseContainer
//! through Microsoft's MXC SDK on Windows (`mxc`, feature `native-sandbox`), otherwise
//! [`NullBackend`] (always `Unavailable`). A network proxy's environment is injected into
//! `Launch::env` before `confine`, on the same path.
//!
//! Self-contained on purpose: nothing here depends on MCP or the rest of the crate, so the
//! runner builds without the `mcp` feature.

mod exec;
#[cfg(all(windows, feature = "native-sandbox"))]
mod mxc;
#[cfg(target_os = "macos")]
mod seatbelt;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::Serialize;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

pub use exec::{shell_launch, CommandOutcome, Exit, Limits, ShellDirs};

/// What the confined processes may reach on the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// No rules: the processes use the network like any program the user runs. What an
    /// unsandboxed launch gets; enforcing backends refuse a policy that asks for it until
    /// they can grant it.
    Unrestricted,
    /// No network access: what every run asks for.
    Blocked,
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
    pub network: Network,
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
        for (path, writable) in folders {
            if writable {
                read_write.push(path);
            } else {
                read.push(path);
            }
        }
        Self {
            read,
            read_write,
            deny,
            network: Network::Blocked,
        }
    }
}

/// Whether a backend can enforce a policy on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Enforced,
    /// Why not, worded for the user.
    Unavailable {
        reason: String,
    },
}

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
    /// Whether enforcement works on this host. Called once per [`Sandbox`] and cached.
    fn probe(&self) -> Probe;
    /// Confines `launch` to `policy`. Only called after `probe` returned `Enforced`, on a
    /// thread that may block; an `Err` refuses the command rather than running it unconfined.
    fn confine(&self, launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String>;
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
    fn take_output(&mut self) -> Vec<Box<dyn Read + Send>>;
    /// The command's own process's exit code once it has exited. Never blocks.
    fn try_wait(&mut self) -> std::io::Result<Option<i32>>;
    /// Kills every process in the tree. May block until they're gone.
    fn kill(&mut self);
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

/// What Settings and the Tools menu show about command sandboxing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct SandboxStatus {
    /// The backend's short name (`none` when this build has none for the platform).
    pub backend: String,
    /// Commands run confined. When false, they can only run unsandboxed, after the user
    /// opts in.
    pub enforced: bool,
    /// Why enforcement is unavailable; `None` when enforced.
    pub reason: Option<String>,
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
    probe: OnceLock<Probe>,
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
        Self {
            backend,
            probe: OnceLock::new(),
        }
    }

    /// The backend's probe, run on first use (it may start test processes) and cached.
    pub fn probe(&self) -> &Probe {
        self.probe.get_or_init(|| {
            let probe = self.backend.probe();
            match &probe {
                Probe::Enforced => tracing::info!(backend = self.backend.name(), "command sandbox enforced"),
                Probe::Unavailable { reason } => {
                    tracing::warn!(backend = self.backend.name(), %reason, "command sandbox unavailable")
                }
            }
            probe
        })
    }

    pub fn enforced(&self) -> bool {
        *self.probe() == Probe::Enforced
    }

    pub fn status(&self) -> SandboxStatus {
        let reason = match self.probe() {
            Probe::Enforced => None,
            Probe::Unavailable { reason } => Some(reason.clone()),
        };
        SandboxStatus {
            backend: self.backend.name().into(),
            enforced: reason.is_none(),
            reason,
        }
    }

    /// The launch path every command takes. An enforcing backend confines `launch`;
    /// otherwise it runs unconfined only when `allow_unsandboxed` (the user's opt-in), and is
    /// refused when not. `Err` texts are tool errors for the model.
    pub async fn run(
        &self,
        launch: Launch,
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
            Probe::Unavailable { .. } if allow_unsandboxed => (Confined::Launch(launch), false),
            Probe::Unavailable { reason } => {
                return Err(format!(
                    "commands are off: no sandbox is available ({reason}) and running \
                     commands without one isn't turned on"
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
            Ok(Confined::Launch(test_launch(if cfg!(windows) {
                "Write-Output confined"
            } else {
                "echo confined"
            })))
        }
    }

    fn test_launch(command: &str) -> Launch {
        let dir = std::env::temp_dir();
        shell_launch(
            command,
            &ShellDirs {
                cwd: dir.clone(),
                home: dir.clone(),
                tmp: dir,
            },
            |name| std::env::var_os(name),
        )
    }

    fn limits() -> Limits {
        Limits {
            // Far beyond a cold shell start on a busy CI runner; free when it's quick.
            timeout: Duration::from_secs(120),
            max_output: 10_000,
        }
    }

    #[tokio::test]
    async fn the_launch_path_enforces_or_needs_the_opt_in() {
        let policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let cancel = CancellationToken::new();
        let echo = if cfg!(windows) {
            "Write-Output plain"
        } else {
            "echo plain"
        };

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

    /// Starts the process itself, as an SDK does: plain pipes, no tree wrapper.
    struct SelfStarting;

    struct Child(std::process::Child);

    impl Started for Child {
        fn take_output(&mut self) -> Vec<Box<dyn Read + Send>> {
            let mut out: Vec<Box<dyn Read + Send>> = Vec::new();
            if let Some(stdout) = self.0.stdout.take() {
                out.push(Box::new(stdout));
            }
            if let Some(stderr) = self.0.stderr.take() {
                out.push(Box::new(stderr));
            }
            out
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

    #[tokio::test]
    async fn a_backend_started_process_is_run_to_its_end_or_cancelled() {
        let policy = SandboxPolicy::for_run(&std::env::temp_dir(), [], vec![]);
        let sandbox = Sandbox::with_backend(Arc::new(SelfStarting));
        let both = if cfg!(windows) {
            "Write-Output out; [Console]::Error.WriteLine('err'); exit 3"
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

        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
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
