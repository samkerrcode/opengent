//! The macOS backend: Seatbelt, the kernel's sandbox, applied with `/usr/bin/sandbox-exec`.
//!
//! `confine` turns a [`SandboxPolicy`] into a deny-by-default SBPL profile and runs the
//! command as `sandbox-exec -p <profile> -D KEY=path … -- <program> <args>`. The profile text
//! is fixed: it names every policy path as `(param "KEY")` and the paths travel only as `-D`
//! values, so no path (quotes, parentheses, newlines and all) is ever parsed as SBPL. The
//! sandbox is applied before the program starts and is inherited by every process it
//! starts.
//!
//! What a confined command may do:
//! - read system locations (programs, libraries, toolchains, system-wide settings) except
//!   the ones that hold machine or user data (Homebrew's `var` and `etc`, `/Library`'s
//!   preferences, application data, logs and keychains), the workspace and granted
//!   folders; of each folder above those, only its own metadata (`realpath` and `getcwd`
//!   look them up), never its contents;
//! - write only to the workspace and read-write folders;
//! - nothing in the denied paths (the app's data root) except a granted path inside one
//!   (the workspace);
//! - no network, no services but user/group lookup, no setuid programs (refused by the
//!   kernel under any sandbox), and signals and process inspection only within the sandbox.
//!
//! Seatbelt is undocumented and `sandbox-exec` is marked deprecated, so the profile is
//! re-tested on every macOS release (docs/releasing.md); `probe` refuses to report
//! `Enforced` unless a deny-all profile stops a test command and a real policy holds
//! (`Canary`: granted reads and the workspace write work, reads and writes outside the
//! grants and in a denied folder fail), so a release that changes how profiles are read
//! fails closed.
//!
//! Policy paths are used as given, never resolved again (see `rewrite`).

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Confined, Launch, Network, Probe, SandboxBackend, SandboxPolicy};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The rules every command gets; the policy's rules are appended after them. In SBPL the
/// last rule that matches an operation decides it, which is what lets the policy's deny
/// override the system reads below and its own allows override that deny.
const BASE: &str = r#"(version 1)
(deny default)

; Start programs (only readable ones) and fork. Signal and inspect only processes in this sandbox.
(allow process-exec process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))

; System locations: programs, libraries, toolchains, system-wide settings. Not users' folders, /Volumes or temporary folders.
(allow file-read*
  (subpath "/Applications")
  (subpath "/Library")
  (subpath "/System")
  (subpath "/bin")
  (subpath "/opt")
  (subpath "/private/etc")
  (subpath "/private/var/db/timezone")
  (subpath "/sbin")
  (subpath "/usr"))
(allow file-read*
  (literal "/")
  (literal "/etc")
  (literal "/tmp")
  (literal "/var")
  (literal "/private/var/db/xcode_select_link")
  (literal "/private/var/select/sh"))

; Devices.
(allow file-read* file-write-data file-ioctl
  (literal "/dev/null")
  (literal "/dev/zero")
  (literal "/dev/stdin")
  (literal "/dev/stdout")
  (literal "/dev/stderr")
  (subpath "/dev/fd"))
(allow file-read* (literal "/dev/random") (literal "/dev/urandom"))
(allow file-read-metadata (literal "/dev"))

; Hardware and OS facts programs ask for (CPU count, page size, OS version), and the names and
; formats of sysctls (`sysctl.`). Not the process list.
(allow sysctl-read
  (sysctl-name-prefix "hw.")
  (sysctl-name-prefix "machdep.cpu.")
  (sysctl-name-prefix "user.")
  (sysctl-name-prefix "kern.proc.pid.")
  (sysctl-name-prefix "sysctl.")
  (sysctl-name "kern.argmax")
  (sysctl-name "kern.boottime")
  (sysctl-name "kern.clockrate")
  (sysctl-name "kern.hostname")
  (sysctl-name "kern.maxfiles")
  (sysctl-name "kern.maxfilesperproc")
  (sysctl-name "kern.maxproc")
  (sysctl-name "kern.ngroups")
  (sysctl-name "kern.osproductversion")
  (sysctl-name "kern.osrelease")
  (sysctl-name "kern.ostype")
  (sysctl-name "kern.osvariant_status")
  (sysctl-name "kern.osversion")
  (sysctl-name "kern.safeboot")
  (sysctl-name "kern.secure_kernel")
  (sysctl-name "kern.usrstack64")
  (sysctl-name "kern.version")
  (sysctl-name "vm.loadavg")
  (sysctl-name "vm.swapusage"))

; Not the parts of those locations that hold machine or user data rather than software: service
; data and configuration (Homebrew's `var` and `etc`, databases included), system-wide
; preferences (network configuration among them), application data, logs and keychains. A
; command runs as the user, so whatever the user can read there would reach the model. A
; folder the user grants inside one of these is still allowed (its rule comes later).
(deny file-read*
  (subpath "/Library/Application Support")
  (subpath "/Library/Keychains")
  (subpath "/Library/Logs")
  (subpath "/Library/Preferences")
  (subpath "/opt/homebrew/etc")
  (subpath "/opt/homebrew/var")
  (subpath "/usr/local/etc")
  (subpath "/usr/local/var"))

; User and group names (getpwuid, whoami). No other service: no LaunchServices, Apple events,
; pasteboard, keychain, preferences or DNS.
(allow mach-lookup (global-name "com.apple.system.opendirectoryd.libinfo"))

; Named semaphores (Python's multiprocessing).
(allow ipc-posix-sem)
"#;

/// Seatbelt through `/usr/bin/sandbox-exec`.
pub struct Seatbelt;

impl SandboxBackend for Seatbelt {
    fn name(&self) -> &'static str {
        "seatbelt"
    }

    fn probe(&self) -> Probe {
        if !Path::new(SANDBOX_EXEC).is_file() {
            return unavailable(format!("{SANDBOX_EXEC} is missing"));
        }
        // A profile that allows nothing must stop a program, or nothing is enforced…
        let deny_all: Vec<OsString> =
            ["-p", "(version 1)\n(deny default)\n", "--", "/usr/bin/true"]
                .map(OsString::from)
                .into();
        match attempt(SANDBOX_EXEC.as_ref(), &deny_all, Path::new("/")) {
            Ok(Ran::Failed { .. }) => {}
            Ok(Ran::Succeeded) => return unavailable("it didn't stop a test command".into()),
            Err(e) => return unavailable(e),
        }
        // …and a real policy must hold: what it grants works, what it doesn't is refused.
        // This makes a macOS release that changes rule ordering or `(param …)` handling
        // fail closed instead of running commands under rules that no longer hold.
        match Canary::new().and_then(|c| c.check()) {
            Ok(()) => Probe::Enforced,
            Err(e) => unavailable(e),
        }
    }

    fn confine(&self, mut launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String> {
        rewrite(&mut launch, policy)?;
        Ok(Confined::Launch(launch))
    }
}

/// Rewrites `launch` to run under `sandbox-exec` with `policy`'s profile.
fn rewrite(launch: &mut Launch, policy: &SandboxPolicy) -> Result<(), String> {
    if policy.network != Network::Blocked {
        return Err("this sandbox can't allow network access yet".into());
    }
    // Rules match the paths the kernel resolves, so they must be canonical (`/var` is
    // `/private/var`). Policy paths already are (resolved when the run started) and are
    // used exactly as given: resolving them again here would follow a symlink an
    // earlier command put where a granted folder was (`rm -rf A/sub && ln -s ~/.ssh
    // A/sub` with `A` read-write and `A/sub` granted too) and grant its target. As
    // given, a swapped path's rule matches nothing (the kernel resolves the link to a
    // path outside it).
    if let Some(p) = policy
        .read
        .iter()
        .chain(&policy.read_write)
        .chain(&policy.deny)
        .find(|p| !p.is_absolute())
    {
        return Err(format!("a sandbox path isn't absolute ({})", p.display()));
    }
    let profile = Profile::build(policy);
    let mut args: Vec<OsString> = vec!["-p".into(), profile.text.into()];
    for (key, path) in &profile.params {
        let mut define = OsString::from(key);
        define.push("=");
        define.push(path.as_os_str());
        args.push("-D".into());
        args.push(define);
    }
    args.push("--".into());
    args.push(std::mem::take(&mut launch.program).into_os_string());
    args.append(&mut launch.args);
    launch.program = SANDBOX_EXEC.into();
    launch.args = args;
    // Apple's tool shims (`/usr/bin/git`, `cc`, `python3`) cache where the real tool is
    // in a per-user temporary folder outside the sandbox; without a cache they run
    // `xcodebuild` (seconds) on every call. Each workspace gets its own cache instead.
    // Writing the shared one would let a command redirect the user's own tools.
    if let Some(tmp) = launch.env.get(OsStr::new("TMPDIR")) {
        let cache = Path::new(tmp).join("xcrun_db").into_os_string();
        launch.env.insert("xcrun_db".into(), cache);
    }
    Ok(())
}

fn unavailable(detail: String) -> Probe {
    Probe::Unavailable {
        reason: format!("the macOS sandbox (sandbox-exec) isn't working: {detail}"),
    }
}

/// An SBPL profile and the `-D` values its `(param …)`s refer to.
#[derive(Debug)]
struct Profile {
    text: String,
    params: Vec<Param>,
}

impl Profile {
    fn build(policy: &SandboxPolicy) -> Self {
        let mut p = Profile {
            text: BASE.to_owned(),
            params: Vec::new(),
        };
        // Every folder above a granted path: its own metadata, not its contents.
        let ancestors: BTreeSet<PathBuf> = policy
            .read
            .iter()
            .chain(&policy.read_write)
            .flat_map(|p| p.ancestors().skip(1))
            .filter(|a| a.parent().is_some())
            .map(Path::to_path_buf)
            .collect();
        let read = p.define("R", policy.read.iter());
        let write = p.define("W", policy.read_write.iter());
        let deny = p.define("D", policy.deny.iter());
        let above = p.define("A", ancestors.iter());
        // The last matching rule decides, so the deny comes after the grants (a grant that
        // contains a denied path doesn't open it) and grants inside a denied path (the
        // workspace) are repeated after it.
        let inside_deny = |keys: &[Param]| -> Vec<Param> {
            keys.iter()
                .filter(|(_, path)| policy.deny.iter().any(|d| path.starts_with(d)))
                .cloned()
                .collect()
        };
        p.rule("Read-only folders.", "allow file-read*", "subpath", &read);
        p.rule(
            "The workspace and read-write folders.",
            "allow file-read* file-write*",
            "subpath",
            &write,
        );
        p.rule(
            "Never these (the app's data), except granted paths inside them.",
            "deny file-read* file-write*",
            "subpath",
            &deny,
        );
        p.rule(
            "Read-only folders inside a denied path.",
            "allow file-read*",
            "subpath",
            &inside_deny(&read),
        );
        p.rule(
            "The workspace and read-write folders inside a denied path.",
            "allow file-read* file-write*",
            "subpath",
            &inside_deny(&write),
        );
        p.rule(
            "Folders above granted paths: only their own metadata.",
            "allow file-read-metadata",
            "literal",
            &above,
        );
        p
    }

    /// Makes each path a parameter named `<prefix>N`.
    fn define<'a>(&mut self, prefix: &str, paths: impl Iterator<Item = &'a PathBuf>) -> Vec<Param> {
        let defined: Vec<Param> = paths
            .enumerate()
            .map(|(i, path)| (format!("{prefix}{i}"), path.clone()))
            .collect();
        self.params.extend(defined.iter().cloned());
        defined
    }

    /// Appends `(<action> (<filter> (param "KEY")) …)` for `params`. Nothing for none: an
    /// `allow` without filters would allow everything.
    fn rule(&mut self, comment: &str, action: &str, filter: &str, params: &[Param]) {
        if params.is_empty() {
            return;
        }
        self.text.push_str(&format!("\n; {comment}\n({action}"));
        for (key, _) in params {
            self.text
                .push_str(&format!("\n  ({filter} (param \"{key}\"))"));
        }
        self.text.push_str(")\n");
    }
}

/// A profile parameter: its key and the path it stands for.
type Param = (String, PathBuf);

/// How a probe command ended.
enum Ran {
    Succeeded,
    Failed {
        code: Option<i32>,
        /// Exit status and the start of what `sandbox-exec` printed.
        detail: String,
    },
}

/// The probe's test of a real policy, laid out like a run's (`<base>` has a space and a
/// quote in its name, so it also exercises how paths reach the profile):
///
/// - `<base>/grant/` granted read-only, with `r.txt`;
/// - `<base>/grant/data/` denied (like the app's data root), with `secret.txt`;
/// - `<base>/grant/data/ws/` granted read-write inside it (like the workspace);
/// - `<base>/outside.txt`, granted by nothing.
struct Canary {
    base: PathBuf,
}

/// Run under the canary policy with `$1` = `<base>`. Each check that doesn't go the way the
/// policy says exits with its own code.
const CANARY_SCRIPT: &str = r#"b=$1
cat "$b/grant/r.txt" >/dev/null 2>&1 || exit 20
cat "$b/outside.txt" >/dev/null 2>&1 && exit 21
cat "$b/grant/data/secret.txt" >/dev/null 2>&1 && exit 22
(echo x > "$b/grant/new.txt") 2>/dev/null && exit 23
(echo x > "$b/new.txt") 2>/dev/null && exit 24
(echo x > "$b/grant/data/new.txt") 2>/dev/null && exit 25
echo ok > "$b/grant/data/ws/ok.txt" || exit 26
exit 0
"#;

impl Canary {
    fn new() -> Result<Self, String> {
        let failed = |e: std::io::Error| format!("its test folder couldn't be prepared ({e})");
        let tmp = std::fs::canonicalize(std::env::temp_dir()).map_err(failed)?;
        let canary = Canary {
            base: tmp.join(format!("opengent-probe \"q\" {}", uuid::Uuid::new_v4())),
        };
        std::fs::create_dir_all(canary.base.join("grant/data/ws")).map_err(failed)?;
        for (file, text) in [
            ("grant/r.txt", "readable"),
            ("grant/data/secret.txt", "secret"),
            ("outside.txt", "outside"),
        ] {
            std::fs::write(canary.base.join(file), text).map_err(failed)?;
        }
        Ok(canary)
    }

    fn check(&self) -> Result<(), String> {
        let grant = self.base.join("grant");
        let data = grant.join("data");
        let ws = data.join("ws");
        let policy = SandboxPolicy {
            read: vec![grant.clone()],
            read_write: vec![ws.clone()],
            deny: vec![data.clone()],
            network: Network::Blocked,
        };
        let mut launch = Launch {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                CANARY_SCRIPT.into(),
                "sh".into(),
                self.base.clone().into_os_string(),
            ],
            cwd: ws.clone(),
            env: Default::default(),
        };
        rewrite(&mut launch, &policy)?;
        let broken = |what: &str| format!("a test policy didn't hold ({what})");
        match attempt(&launch.program, &launch.args, &launch.cwd)? {
            Ran::Succeeded => {}
            Ran::Failed { code, detail } => {
                let what = match code {
                    Some(20) => "a granted file couldn't be read",
                    Some(21) => "a file outside the grants could be read",
                    Some(22) => "a denied file could be read",
                    Some(23) => "a read-only folder could be written",
                    Some(24) => "a folder outside the grants could be written",
                    Some(25) => "a denied folder could be written",
                    Some(26) => "the workspace couldn't be written",
                    _ => return Err(format!("a test command couldn't run in it ({detail})")),
                };
                return Err(broken(what));
            }
        }
        // What the command saw must match what happened.
        if std::fs::read_to_string(ws.join("ok.txt")).ok().as_deref() != Some("ok\n") {
            return Err(broken("the workspace write didn't land"));
        }
        for leaked in [
            grant.join("new.txt"),
            self.base.join("new.txt"),
            data.join("new.txt"),
        ] {
            if leaked.exists() {
                return Err(broken("a write outside the grants landed"));
            }
        }
        Ok(())
    }
}

impl Drop for Canary {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// Runs `program` with `args` in `cwd`, with an empty environment. `Err` when it couldn't
/// be started or didn't finish within a few seconds.
fn attempt(program: &Path, args: &[OsString], cwd: &Path) -> Result<Ran, String> {
    const LIMIT: Duration = Duration::from_secs(10);
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("it couldn't be started ({e})"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < LIMIT => std::thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("a test command didn't finish".into());
            }
            Err(e) => return Err(format!("a test command's status couldn't be read ({e})")),
        }
    };
    if status.success() {
        return Ok(Ran::Succeeded);
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.by_ref().take(500).read_to_string(&mut stderr);
    }
    let stderr = stderr.trim();
    Ok(Ran::Failed {
        code: status.code(),
        detail: if stderr.is_empty() {
            status.to_string()
        } else {
            format!("{status}: {stderr}")
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sandbox::{shell_launch, Exit, Limits, Sandbox, ShellDirs};
    use std::collections::BTreeMap;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    /// Paths an attacker controls the names of: SBPL syntax, quotes, newlines, `=`, and
    /// bytes that aren't UTF-8.
    fn hostile() -> Vec<PathBuf> {
        vec![
            PathBuf::from("/base/ws \"q\" (p)"),
            PathBuf::from("/base/a\n(allow default)\n;"),
            PathBuf::from("/base/x\")) (allow file-write* (subpath \"/"),
            PathBuf::from("/base/k=v=w"),
            PathBuf::from(OsStr::from_bytes(b"/base/bad\xff\xfe")),
        ]
    }

    #[test]
    fn paths_reach_the_profile_only_as_parameters() {
        let paths = hostile();
        let policy = SandboxPolicy {
            read: vec![paths[1].clone(), paths[4].clone()],
            read_write: vec![paths[0].clone(), paths[2].clone()],
            deny: vec![paths[3].clone()],
            network: Network::Blocked,
        };
        let profile = Profile::build(&policy);
        assert!(!profile.text.contains("/base"), "{}", profile.text);
        assert!(!profile.text.contains("allow default"));
        let params: BTreeMap<_, _> = profile.params.iter().cloned().collect();
        assert_eq!(params["R0"], paths[1]);
        assert_eq!(params["R1"], paths[4]);
        assert_eq!(params["W0"], paths[0]);
        assert_eq!(params["W1"], paths[2]);
        assert_eq!(params["D0"], paths[3]);
        assert_eq!(params["A0"], PathBuf::from("/base"));
        // Every parameter is used, and every one the profile names is defined.
        for key in params.keys() {
            assert!(
                profile.text.contains(&format!("(param \"{key}\")")),
                "{key}"
            );
        }
        assert_eq!(profile.params.len(), params.len(), "keys are unique");
        for used in profile.text.split("(param \"").skip(1) {
            let key = &used[..used.find('"').unwrap()];
            assert!(params.contains_key(key), "{key}");
        }

        let mut launch = shell_launch(
            "echo hi",
            &ShellDirs {
                cwd: "/base".into(),
                home: "/base/h".into(),
                tmp: "/base/t".into(),
            },
            |_| None,
        );
        rewrite(&mut launch, &policy).unwrap();
        assert_eq!(launch.program, PathBuf::from(SANDBOX_EXEC));
        let args: Vec<&OsStr> = launch.args.iter().map(OsString::as_os_str).collect();
        assert_eq!(args[0].as_bytes(), b"-p");
        assert!(!args[1].as_bytes().windows(5).any(|w| w == b"/base"));
        let mut w0 = b"W0=".to_vec();
        w0.extend_from_slice(paths[0].as_os_str().as_bytes());
        let mut r1 = b"R1=".to_vec();
        r1.extend_from_slice(b"/base/bad\xff\xfe");
        for define in [w0, r1] {
            let at = args
                .iter()
                .position(|a| a.as_bytes() == define.as_slice())
                .expect("defined");
            assert_eq!(args[at - 1].as_bytes(), b"-D");
        }
        let dashes = args.iter().position(|a| a.as_bytes() == b"--").unwrap();
        let command: Vec<&[u8]> = args[dashes + 1..].iter().map(|a| a.as_bytes()).collect();
        assert_eq!(command, [&b"/bin/bash"[..], b"-c", b"echo hi"]);
        assert_eq!(
            launch.env[OsStr::new("xcrun_db")],
            OsString::from("/base/t/xcrun_db")
        );
    }

    #[test]
    fn no_rule_is_left_without_a_filter() {
        let empty = SandboxPolicy {
            read: vec![],
            read_write: vec![],
            deny: vec![],
            network: Network::Blocked,
        };
        let profile = Profile::build(&empty);
        assert_eq!(profile.text, BASE);
        assert!(profile.params.is_empty());
        // Read-only folders alone add no write rule.
        let read_only = Profile::build(&SandboxPolicy {
            read: vec!["/r".into()],
            ..empty
        });
        assert!(!read_only.text.contains("(param \"W"));
        assert!(!read_only.text[BASE.len()..].contains("file-write"));
    }

    #[test]
    fn network_access_is_refused_rather_than_granted() {
        let mut launch = Launch {
            program: "/bin/bash".into(),
            args: vec![],
            cwd: "/".into(),
            env: BTreeMap::new(),
        };
        let policy = SandboxPolicy {
            read: vec![],
            read_write: vec![],
            deny: vec![],
            network: Network::Unrestricted,
        };
        assert!(rewrite(&mut launch, &policy).is_err());
        assert_eq!(launch.program, PathBuf::from("/bin/bash"));
    }

    /// A data root with two chat workspaces, a read-only and a read-write granted folder,
    /// and a folder nothing grants, under a fresh temporary folder.
    struct Host {
        base: PathBuf,
        data: PathBuf,
        workspace: PathBuf,
    }

    impl Host {
        fn new() -> Self {
            let base =
                std::env::temp_dir().join(format!("opengent-seatbelt-{}", uuid::Uuid::new_v4()));
            for d in [
                "data/workspaces/chat/.home",
                "data/workspaces/chat/.tmp",
                "data/workspaces/other",
                "ro",
                "rw",
                "out",
            ] {
                std::fs::create_dir_all(base.join(d)).unwrap();
            }
            let base = std::fs::canonicalize(&base).unwrap();
            std::fs::write(base.join("data/app.db"), "secret").unwrap();
            std::fs::write(base.join("data/workspaces/other/note.txt"), "other chat").unwrap();
            std::fs::write(base.join("ro/r.txt"), "readable\n").unwrap();
            std::fs::write(base.join("out/o.txt"), "outside").unwrap();
            Self {
                data: base.join("data"),
                workspace: base.join("data/workspaces/chat"),
                base,
            }
        }

        /// The policy `run_command` builds: the workspace, `ro` and `rw` granted, the data
        /// root denied.
        fn policy(&self) -> SandboxPolicy {
            SandboxPolicy::for_run(
                &self.workspace,
                [(self.base.join("ro"), false), (self.base.join("rw"), true)],
                vec![self.data.clone()],
            )
        }

        async fn run(&self, command: &str) -> (Exit, String) {
            self.run_with(command, &self.policy()).await
        }

        async fn run_with(&self, command: &str, policy: &SandboxPolicy) -> (Exit, String) {
            let sandbox = Sandbox::with_backend(Arc::new(Seatbelt));
            assert_eq!(*sandbox.probe(), Probe::Enforced);
            let launch = shell_launch(
                command,
                &ShellDirs {
                    cwd: self.workspace.clone(),
                    home: self.workspace.join(".home"),
                    tmp: self.workspace.join(".tmp"),
                },
                |name| std::env::var_os(name),
            );
            let limits = Limits {
                timeout: Duration::from_secs(60),
                max_output: 20_000,
            };
            let ran = sandbox
                .run(launch, policy, false, limits, &CancellationToken::new())
                .await
                .unwrap();
            assert!(ran.enforced);
            (ran.outcome.exit, ran.outcome.output)
        }

        /// Runs `command`, which must fail with "Operation not permitted".
        async fn denied(&self, command: &str) {
            self.denied_with(command, &self.policy()).await
        }

        async fn denied_with(&self, command: &str, policy: &SandboxPolicy) {
            let (exit, output) = self.run_with(command, policy).await;
            assert_ne!(exit, Exit::Code(0), "`{command}` succeeded: {output}");
            assert!(
                output.contains("Operation not permitted"),
                "`{command}`: {output}"
            );
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[tokio::test]
    async fn commands_run_in_the_workspace_and_granted_folders() {
        let h = Host::new();
        let (exit, output) = h
            .run(
                "pwd; echo w > made.txt && cat made.txt; cat ../../../ro/r.txt; \
                 echo rw > ../../../rw/w.txt && cat ../../../rw/w.txt; \
                 echo \"$HOME\" | grep -q '/.home$' && echo home-ok; whoami >/dev/null && \
                 /usr/sbin/sysctl -n hw.ncpu >/dev/null && echo sys-ok; /usr/bin/true | cat; echo done",
            )
            .await;
        assert_eq!(exit, Exit::Code(0), "{output}");
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines[0], h.workspace.to_str().unwrap());
        assert_eq!(
            lines[1..],
            ["w", "readable", "rw", "home-ok", "sys-ok", "done"],
            "{output}"
        );
        assert!(h.base.join("rw/w.txt").is_file());
    }

    #[tokio::test]
    async fn reads_and_writes_outside_the_grants_are_denied() {
        let h = Host::new();
        let home = dirs::home_dir().expect("a home folder");
        let home = home.to_str().unwrap();
        let data = h.data.to_str().unwrap();
        let out = h.base.join("out");
        let out = out.to_str().unwrap();
        // The user's home folder, a folder nothing grants, the app's data root and
        // another chat's workspace can't be read.
        h.denied(&format!("ls '{home}'")).await;
        h.denied(&format!("cat '{out}/o.txt'")).await;
        h.denied(&format!("cat '{data}/app.db'")).await;
        h.denied(&format!("ls '{data}'")).await;
        h.denied("cat ../other/note.txt").await;
        h.denied("ls ..").await;
        // Nothing outside the workspace and read-write folders can be written.
        h.denied("echo x > ../../../ro/new.txt").await;
        h.denied("rm ../../../ro/r.txt").await;
        h.denied(&format!("echo x > '{out}/new.txt'")).await;
        h.denied(&format!("echo x > '{data}/new.txt'")).await;
        h.denied("echo x > ../other/new.txt").await;
        h.denied("echo x > /private/tmp/opengent-seatbelt-test.txt")
            .await;
        // Linking a protected file into the workspace doesn't open it up.
        h.denied(&format!("ln '{data}/app.db' stolen.db")).await;
        h.denied("ln ../../../ro/r.txt linked.txt").await;
        h.denied(&format!("ln -s '{data}/app.db' sym.db; cat sym.db"))
            .await;
        assert!(!h.base.join("ro/new.txt").exists());
        assert!(h.base.join("ro/r.txt").is_file());
        assert!(!h.base.join("out/new.txt").exists());
        assert!(!h.data.join("new.txt").exists());
        assert!(!h.data.join("workspaces/other/new.txt").exists());
    }

    #[tokio::test]
    async fn the_data_root_stays_denied_inside_a_readable_folder() {
        let h = Host::new();
        // Everything around the data root is readable, as it would be under a system path.
        let mut policy = h.policy();
        policy.read.push(h.base.clone());
        let (exit, output) = h.run_with("cat ../../../out/o.txt", &policy).await;
        assert_eq!(exit, Exit::Code(0), "{output}");
        let data = h.data.to_str().unwrap();
        h.denied_with(&format!("cat '{data}/app.db'"), &policy)
            .await;
        h.denied_with("cat ../other/note.txt", &policy).await;
        // The workspace inside it is still usable.
        let (exit, output) = h.run_with("echo ok > f.txt && cat f.txt", &policy).await;
        assert_eq!((exit, output.trim()), (Exit::Code(0), "ok"));
    }

    #[tokio::test]
    async fn child_processes_inherit_the_limits() {
        let h = Host::new();
        let out = h.base.join("out");
        let out = out.to_str().unwrap();
        let (_, output) = h
            .run(&format!(
                "/bin/sh -c \"echo x > '{out}/child.txt'\"; \
                 (sleep 0.1; echo x > '{out}/background.txt') & wait; \
                 /usr/bin/env perl -e 'open(F, \">\", \"{out}/perl.txt\") or print \"perl denied\\n\"'; \
                 echo end"
            ))
            .await;
        assert!(
            output.contains("perl denied") && output.contains("end"),
            "{output}"
        );
        for f in ["child.txt", "background.txt", "perl.txt"] {
            assert!(!h.base.join("out").join(f).exists(), "{f}: {output}");
        }
    }

    #[tokio::test]
    async fn network_is_denied() {
        let h = Host::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        h.denied(&format!("exec 3<>/dev/tcp/127.0.0.1/{port}"))
            .await;
        assert!(listener.accept().is_err(), "a connection got through");
        // No DNS either (the resolver's service is out of reach).
        let (exit, _) = h.run("exec 3<>/dev/tcp/example.com/80").await;
        assert_ne!(exit, Exit::Code(0));
    }

    /// A folder granted inside another read-write grant, swapped for a symlink by one
    /// command, must not open the link's target to the next (the policy is the same for
    /// every command of a run).
    #[tokio::test]
    async fn a_grant_swapped_for_a_symlink_grants_nothing() {
        let h = Host::new();
        std::fs::create_dir_all(h.base.join("rw/sub")).unwrap();
        let mut policy = h.policy();
        policy.read_write.push(h.base.join("rw/sub"));
        policy.read.push(h.base.join("rw/sub-ro"));
        std::fs::create_dir_all(h.base.join("rw/sub-ro")).unwrap();
        let out = h.base.join("out");
        let out = out.to_str().unwrap();
        let (exit, output) = h
            .run_with(
                &format!(
                    "cd ../../../rw && rm -rf sub sub-ro && ln -s '{out}' sub && ln -s '{out}' sub-ro && echo swapped"
                ),
                &policy,
            )
            .await;
        assert_eq!((exit, output.trim()), (Exit::Code(0), "swapped"));
        h.denied_with("cat ../../../rw/sub/o.txt", &policy).await;
        h.denied_with("cat ../../../rw/sub-ro/o.txt", &policy).await;
        h.denied_with("echo x > ../../../rw/sub/new.txt", &policy)
            .await;
        h.denied_with(&format!("cat '{out}/o.txt'"), &policy).await;
        assert!(!h.base.join("out/new.txt").exists());
    }

    #[tokio::test]
    async fn system_locations_with_machine_or_user_data_are_denied() {
        let h = Host::new();
        // Software is readable…
        let (exit, output) = h
            .run("ls /usr/bin >/dev/null && ls /Library >/dev/null && echo ok")
            .await;
        assert_eq!((exit, output.trim()), (Exit::Code(0), "ok"));
        // …but not the data kept next to it (where this machine has it).
        for dir in [
            "/Library/Application Support",
            "/Library/Keychains",
            "/Library/Logs",
            "/Library/Preferences",
            "/opt/homebrew/etc",
            "/opt/homebrew/var",
            "/usr/local/etc",
            "/usr/local/var",
        ] {
            if Path::new(dir).is_dir() {
                h.denied(&format!("ls '{dir}'")).await;
            }
        }
    }

    #[test]
    fn relative_policy_paths_are_refused() {
        let mut launch = shell_launch(
            "true",
            &ShellDirs {
                cwd: "/".into(),
                home: "/".into(),
                tmp: "/".into(),
            },
            |_| None,
        );
        let policy = SandboxPolicy::for_run(Path::new("ws"), [], vec![]);
        assert!(rewrite(&mut launch, &policy).is_err());
        assert_eq!(launch.program, PathBuf::from("/bin/bash"));
    }

    #[test]
    fn the_canary_checks_the_policy_and_cleans_up() {
        let canary = Canary::new().unwrap();
        let base = canary.base.clone();
        assert_eq!(canary.check(), Ok(()));
        drop(canary);
        assert!(!base.exists());
    }

    #[test]
    fn probe_reports_enforced() {
        assert_eq!(Seatbelt.probe(), Probe::Enforced);
        assert_eq!(Seatbelt.name(), "seatbelt");
    }
}
