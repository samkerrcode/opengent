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
//! - write only to the workspace and read-write folders, and in read-write granted folders
//!   not git's executable configuration ([`REPO_METADATA`]);
//! - nothing in the denied paths (the app's data root) except a granted path inside one
//!   (the workspace);
//! - no network, no services but user/group lookup, no setuid programs (refused by the
//!   kernel under any sandbox), and signals and process inspection only within the sandbox;
//! - with a proxy ([`Network::Proxy`]): connections to that one port on loopback and
//!   nowhere else (no DNS: the proxy resolves names), plus what TLS needs, macOS's
//!   certificate trust services and Homebrew OpenSSL's certificate bundles. Its profile also
//!   allows looking up one service that doesn't exist, named after the command: how the
//!   proxy tells the command's processes from other programs (`peer`).
//!
//! Seatbelt is undocumented and `sandbox-exec` is marked deprecated, so the profile is
//! re-tested on every macOS release (docs/releasing.md); `probe` refuses to report
//! `Enforced` unless a deny-all profile stops a test command and a real policy holds
//! (`Canary`: granted reads and the workspace write work, reads and writes outside the
//! grants and in a denied folder fail, a guarded `.git` can't be made, nor its hooks,
//! configuration or a submodule's folder changed), so a release that
//! changes how profiles are read fails closed.
//!
//! Policy paths are used as given, never resolved again (see `rewrite`).

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::peer::{self, Caller, CommandId};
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
  (literal "/private/var/select/developer_dir")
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
; Except Xcode's license record: with Xcode installed, Apple's tool shims (`/usr/bin/git`, `cc`)
; refuse to run unless they can read that the license was accepted.
(allow file-read* (literal "/Library/Preferences/com.apple.dt.Xcode.plist"))
; And Homebrew git's system-wide settings: git stops when it can't read them.
(allow file-read* (regex #"^/(opt/homebrew|usr/local)/etc/git(config|attributes)$"))

; User and group names (getpwuid, whoami). No other service: no LaunchServices, Apple events,
; pasteboard, keychain, preferences or DNS.
(allow mach-lookup (global-name "com.apple.system.opendirectoryd.libinfo"))

; Named semaphores (Python's multiprocessing).
(allow ipc-posix-sem)
"#;

/// Added for a command with a proxy (`{PORT}` is the proxy's port, a number; `{SERVICE}` is
/// [`CommandId::service`], letters, digits, `-` and `.`). Its own
/// connections may go only to that port on loopback. TLS certificate checks of programs
/// built on macOS's own TLS go through its trust services (`TrustEvaluationAgent` for
/// SecureTransport, as `/usr/bin/curl` and Apple's git use it; `trustd.agent` for the
/// current API, as Go and Swift programs use it), and Homebrew's OpenSSL reads its
/// certificate bundles (public certificates) from its otherwise unreadable `etc`.
const PROXY: &str = r#"
; The command's network proxy, and no other address or port.
(allow network-outbound (remote ip "localhost:{PORT}"))

; Not a service: marks this command's processes, so that its proxy takes connections from them only.
(allow mach-lookup (global-name "{SERVICE}"))

; TLS certificate checks.
(allow mach-lookup
  (global-name "com.apple.TrustEvaluationAgent")
  (global-name "com.apple.trustd.agent"))
(allow file-read*
  (regex #"^/(opt/homebrew|usr/local)/etc/ca-certificates(/|$)")
  (regex #"^/(opt/homebrew|usr/local)/etc/openssl(@[0-9.]+)?/(cert\.pem$|certs(/|$))"))
"#;

/// What a command may not write in a guarded folder ([`SandboxPolicy::guard_repos`]): what
/// git runs or reads its configuration from, so a planted entry would run unsandboxed at the
/// user's next `git` command. In a git folder — the main one, a submodule's (`modules/…/`) or
/// a linked worktree's (`worktrees/…/`):
///
/// - any `.git` entry itself (no new repository, gitfile, rename or removal);
/// - `config`, `config.worktree`, `commondir` (where the shared configuration is read from),
///   `hooks/` and `info/attributes`;
/// - the folders that hold them, `info`, `modules` and `worktrees`, and every folder inside
///   `modules/` or `worktrees/` (a submodule's or worktree's git folder, or one above it):
///   Seatbelt checks only a moved folder's own path, so a prepared copy moved into place
///   would carry its own configuration. Folders git makes there while working (`objects`,
///   `refs`, `logs`, `rr-cache` and a rebase's or cherry-pick's state, in lowercase as git
///   writes them) stay allowed.
///
/// Objects, refs, the index, `HEAD` and logs stay writable, so commits work. Letters match
/// either case (APFS and HFS+ are usually case-insensitive), except in the allowed folders.
/// No policy path is in this text.
const REPO_METADATA: &str = r#"      (regex #"/\.[Gg][Ii][Tt]$")
      (regex #"/\.[Gg][Ii][Tt]/(([Mm][Oo][Dd][Uu][Ll][Ee][Ss]|[Ww][Oo][Rr][Kk][Tt][Rr][Ee][Ee][Ss])/.+/)?([Cc][Oo][Nn][Ff][Ii][Gg](\.[Ww][Oo][Rr][Kk][Tt][Rr][Ee][Ee])?|[Cc][Oo][Mm][Mm][Oo][Nn][Dd][Ii][Rr]|[Ii][Nn][Ff][Oo](/[Aa][Tt][Tt][Rr][Ii][Bb][Uu][Tt][Ee][Ss])?|[Mm][Oo][Dd][Uu][Ll][Ee][Ss]|[Ww][Oo][Rr][Kk][Tt][Rr][Ee][Ee][Ss])$")
      (regex #"/\.[Gg][Ii][Tt]/(([Mm][Oo][Dd][Uu][Ll][Ee][Ss]|[Ww][Oo][Rr][Kk][Tt][Rr][Ee][Ee][Ss])/.+/)?[Hh][Oo][Oo][Kk][Ss](/|$)")
      (require-all
        (vnode-type DIRECTORY)
        (regex #"/\.[Gg][Ii][Tt]/([Mm][Oo][Dd][Uu][Ll][Ee][Ss]|[Ww][Oo][Rr][Kk][Tt][Rr][Ee][Ee][Ss])/.+$")
        (require-not
          (regex #"/\.[Gg][Ii][Tt]/([Mm][Oo][Dd][Uu][Ll][Ee][Ss]|[Ww][Oo][Rr][Kk][Tt][Rr][Ee][Ee][Ss])/.+/(objects|refs|logs|rr-cache|rebase-merge|rebase-apply|sequencer)(/|$)")))"#;

/// Seatbelt through `/usr/bin/sandbox-exec`.
pub struct Seatbelt;

impl SandboxBackend for Seatbelt {
    fn name(&self) -> &'static str {
        "seatbelt"
    }

    /// `Unavailable` only where `sandbox-exec` is missing; it ships with every supported
    /// macOS, so any other failure is `Failed` and the user's unsandboxed opt-in is never
    /// used as a fallback here.
    fn probe(&self) -> Probe {
        probe_with(Path::new(SANDBOX_EXEC))
    }

    fn confine(&self, mut launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String> {
        rewrite(&mut launch, policy)?;
        Ok(Confined::Launch(launch))
    }

    /// A command given a proxy port must reach it, and neither another port on loopback nor
    /// a private network: a macOS release that reads `remote ip` differently leaves commands
    /// without network rather than with more of it. So does one where the proxy can't tell the
    /// command's connections from another program's.
    fn probe_network(&self) -> bool {
        match network_canary() {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "the macOS sandbox's network check failed");
                false
            }
        }
    }
}

/// [`Seatbelt::probe`] with `exec` standing in for `sandbox-exec` in the deny-all check.
fn probe_with(exec: &Path) -> Probe {
    if !exec.is_file() {
        return Probe::Unavailable {
            reason: format!(
                "the macOS sandbox isn't available: {} is missing",
                exec.display()
            ),
        };
    }
    // A profile that allows nothing must stop a program, or nothing is enforced…
    let deny_all: Vec<OsString> = ["-p", "(version 1)\n(deny default)\n", "--", "/usr/bin/true"]
        .map(OsString::from)
        .into();
    match attempt(exec, &deny_all, Path::new("/")) {
        Ok(Ran::Failed { .. }) => {}
        Ok(Ran::Succeeded) => return failed("it didn't stop a test command".into()),
        Err(e) => return failed(e),
    }
    // …and a real policy must hold: what it grants works, what it doesn't is refused.
    // This makes a macOS release that changes rule ordering or `(param …)` handling
    // fail closed instead of running commands under rules that no longer hold.
    match Canary::new().and_then(|c| c.check()) {
        Ok(()) => Probe::Enforced,
        Err(e) => failed(e),
    }
}

/// Run with `$1` = the proxy's port and `$2` = another listening port. The stand-in proxy
/// answers once it knows who connected.
const NETWORK_CANARY: &str = r#"exec 3<>"/dev/tcp/127.0.0.1/$1" || exit 30
(exec 4<>"/dev/tcp/127.0.0.1/$2") 2>/dev/null && exit 31
read -r -t 8 answer <&3
[ "$answer" = command ] || exit 32
exit 0
"#;

/// Run with `$1` = an address and `$2` = a port the sandbox must refuse. Only the kernel's own
/// refusal (EPERM; the environment is empty, so its text is in English) counts: a connection
/// refused by the other end, timed out or without a route got past the sandbox.
const REFUSED_CANARY: &str = r#"message=$( { exec 3<>"/dev/tcp/$1/$2"; } 2>&1 ) && exit 33
case "$message" in *"Operation not permitted"*) exit 0 ;; esac
printf '%s\n' "$message" >&2
exit 34
"#;

/// An address on a private network. Nothing needs to be there: Seatbelt refuses a connection
/// before anything is sent, so its refusal is certain either way. This process never
/// connects to the local network itself, which would make macOS 15 and later ask the user
/// to let the app find devices on it.
const PRIVATE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 168, 0, 1), 80);

fn bash(script: &str, args: [String; 2]) -> Launch {
    let mut all: Vec<OsString> = vec!["-c".into(), script.into(), "bash".into()];
    all.extend(args.map(OsString::from));
    Launch {
        program: "/bin/bash".into(),
        args: all,
        cwd: "/".into(),
        env: Default::default(),
    }
}

/// Whether the sandbox `confine` puts a command in refuses it a connection to `target`.
fn refuses(
    target: SocketAddrV4,
    confine: impl FnOnce(&mut Launch) -> Result<(), String>,
) -> Result<(), String> {
    let mut launch = bash(
        REFUSED_CANARY,
        [target.ip().to_string(), target.port().to_string()],
    );
    confine(&mut launch)?;
    match attempt(&launch.program, &launch.args, &launch.cwd)? {
        Ran::Succeeded => Ok(()),
        Ran::Failed { code: Some(33), .. } => Err("it could be reached".into()),
        Ran::Failed { detail, .. } => Err(format!("the sandbox didn't refuse it ({detail})")),
    }
}

fn network_canary() -> Result<(), String> {
    let listen = || {
        TcpListener::bind("127.0.0.1:0")
            .and_then(|l| match l.local_addr()? {
                SocketAddr::V4(address) => Ok((address, l)),
                SocketAddr::V6(_) => Err(std::io::ErrorKind::AddrNotAvailable.into()),
            })
            .map_err(|e| format!("couldn't listen on loopback ({e})"))
    };
    let (proxy, listener) = listen()?;
    // Kept open for the check: a connection would complete in the backlog.
    let (other, _other) = listen()?;
    let id = CommandId::new();
    let policy = SandboxPolicy {
        read: vec![],
        read_write: vec![],
        deny: vec![],
        guard_repos: vec![],
        network: Network::Proxy {
            port: proxy.port(),
            id,
        },
        local_ports: Vec::new(),
    };
    refuses(PRIVATE, |launch| rewrite(launch, &policy))
        .map_err(|e| format!("a private network address isn't closed to commands: {e}"))?;
    let mut launch = bash(
        NETWORK_CANARY,
        [proxy.port().to_string(), other.port().to_string()],
    );
    rewrite(&mut launch, &policy)?;
    let over = AtomicBool::new(false);
    let ran = std::thread::scope(|s| {
        s.spawn(|| answer_canary(&listener, id, proxy, &over));
        let ran = attempt(&launch.program, &launch.args, &launch.cwd);
        over.store(true, Ordering::Relaxed);
        ran
    })?;
    match ran {
        Ran::Succeeded => {}
        Ran::Failed { code, detail } => {
            return Err(match code {
                Some(30) => "the proxy's port couldn't be reached".into(),
                Some(31) => "another loopback port could be reached".into(),
                Some(32) => "a command's connection couldn't be told from another program's".into(),
                _ => format!("its test command failed ({detail})"),
            })
        }
    }
    // This process is any other program: found, and not taken for the command.
    let own = TcpStream::connect(proxy).and_then(|s| Ok((s.local_addr()?, s)));
    match own {
        Ok((SocketAddr::V4(from), _stream)) if peer::classify(id, from, proxy) == Caller::Other => {
            Ok(())
        }
        _ => Err("another program's connection couldn't be told from a command's".into()),
    }
}

/// Stands in for the proxy until `over`: tells whoever connects whether it is the command
/// `id`, and not just any command.
fn answer_canary(listener: &TcpListener, id: CommandId, proxy: SocketAddrV4, over: &AtomicBool) {
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    while !over.load(Ordering::Relaxed) {
        let Ok((mut stream, SocketAddr::V4(from))) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        let command = peer::classify(id, from, proxy) == Caller::Command
            && peer::classify(CommandId::new(), from, proxy) == Caller::Other;
        let answer: &[u8] = if command { b"command\n" } else { b"other\n" };
        let _ = stream.write_all(answer);
    }
}

/// Rewrites `launch` to run under `sandbox-exec` with `policy`'s profile.
fn rewrite(launch: &mut Launch, policy: &SandboxPolicy) -> Result<(), String> {
    if policy.network == Network::Unrestricted {
        return Err("this sandbox doesn't allow unrestricted network access".into());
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
        .chain(&policy.guard_repos)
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

fn failed(detail: String) -> Probe {
    Probe::Failed {
        reason: format!("the macOS sandbox (sandbox-exec) failed its check: {detail}"),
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
        let guard = p.define("G", policy.guard_repos.iter());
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
        p.guard(&guard);
        p.rule(
            "Folders above granted paths: only their own metadata.",
            "allow file-read-metadata",
            "literal",
            &above,
        );
        if let Network::Proxy { port, id } = policy.network {
            // Numbers (the id in hex): nothing a policy holds is ever parsed as SBPL.
            p.text.push_str(
                &PROXY
                    .replace("{PORT}", &port.to_string())
                    .replace("{SERVICE}", &id.service()),
            );
            if !policy.local_ports.is_empty() {
                p.text
                    .push_str("\n; Services on this computer the user allowed, by port.\n");
                for local in &policy.local_ports {
                    p.text.push_str(&format!(
                        "(allow network-outbound (remote ip \"localhost:{local}\"))\n"
                    ));
                }
            }
        }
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

    /// Appends the deny of [`REPO_METADATA`] writes inside `params`. After every rule that
    /// allows writes, so it decides. Nothing for none.
    fn guard(&mut self, params: &[Param]) {
        if params.is_empty() {
            return;
        }
        self.text.push_str(
            "\n; Git's executable configuration in read-write granted folders: it would run outside the sandbox.\n\
             (deny file-write*\n  (require-all\n    (require-any",
        );
        for (key, _) in params {
            self.text
                .push_str(&format!("\n      (subpath (param \"{key}\"))"));
        }
        self.text.push_str(")\n    (require-any\n");
        self.text.push_str(REPO_METADATA);
        self.text.push_str(")))\n");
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
/// - `<base>/grant/data/ws/` granted read-write inside it (like the workspace), with its
///   repositories guarded (like a read-write granted folder);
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
mkdir -p "$b/grant/data/ws/r/.GIT" 2>/dev/null && exit 27
q="$b/grant/data/ws/q/.git"
(echo x > "$q/hooks/h") 2>/dev/null && exit 28
(echo x >> "$q/config") 2>/dev/null && exit 28
mv "$q/modules/m" "$q/modules/n" 2>/dev/null && exit 29
exit 0
"#;

impl Canary {
    fn new() -> Result<Self, String> {
        let failed = |e: std::io::Error| format!("its test folder couldn't be prepared ({e})");
        let tmp = std::fs::canonicalize(std::env::temp_dir()).map_err(failed)?;
        let canary = Canary {
            base: tmp.join(format!("opengent-probe \"q\" {}", uuid::Uuid::new_v4())),
        };
        for dir in [
            "grant/data/ws/q/.git/hooks",
            "grant/data/ws/q/.git/modules/m",
        ] {
            std::fs::create_dir_all(canary.base.join(dir)).map_err(failed)?;
        }
        for (file, text) in [
            ("grant/r.txt", "readable"),
            ("grant/data/secret.txt", "secret"),
            ("outside.txt", "outside"),
            ("grant/data/ws/q/.git/config", ""),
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
            guard_repos: vec![ws.clone()],
            network: Network::Blocked,
            local_ports: Vec::new(),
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
                    Some(27) => "a guarded repository folder could be made",
                    Some(28) => "a guarded repository's hooks or configuration could be written",
                    Some(29) => "a guarded repository's submodule folder could be moved",
                    _ => return Err(format!("a test command couldn't run in it ({detail})")),
                };
                return Err(broken(what));
            }
        }
        // What the command saw must match what happened.
        if std::fs::read_to_string(ws.join("ok.txt")).ok().as_deref() != Some("ok\n") {
            return Err(broken("the workspace write didn't land"));
        }
        if std::fs::read_to_string(ws.join("q/.git/config"))
            .ok()
            .as_deref()
            != Some("")
        {
            return Err(broken("a guarded repository's configuration changed"));
        }
        for leaked in [
            grant.join("new.txt"),
            self.base.join("new.txt"),
            data.join("new.txt"),
            ws.join("r/.GIT"),
            ws.join("q/.git/hooks/h"),
            ws.join("q/.git/modules/n"),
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
    use crate::sandbox::network::{address_kind, AddressKind};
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
            guard_repos: vec![],
            network: Network::Blocked,
            local_ports: Vec::new(),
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
            guard_repos: vec![],
            network: Network::Blocked,
            local_ports: Vec::new(),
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
            guard_repos: vec![],
            network: Network::Unrestricted,
            local_ports: Vec::new(),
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
            assert_eq!(sandbox.probe(), Probe::Enforced);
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
                pause: None,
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

    /// In a read-write granted folder, nothing git would run outside the sandbox can be
    /// written (#141); commits, branches and git in the workspace still work.
    #[tokio::test]
    async fn git_configuration_in_granted_folders_is_write_protected() {
        let h = Host::new();
        let repo = h.base.join("rw/repo");
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .args(["-c", "init.defaultBranch=main"])
                .args(args)
                .current_dir(&repo)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        std::fs::create_dir_all(&repo).unwrap();
        git(&["init", "-q"]);
        std::fs::create_dir_all(repo.join(".git/modules/m/hooks")).unwrap();
        std::fs::write(repo.join(".git/modules/m/config"), "[core]\n").unwrap();
        std::fs::create_dir_all(repo.join(".git/worktrees/w")).unwrap();
        std::fs::write(repo.join("plain.txt"), "x").unwrap();
        let config = std::fs::read(repo.join(".git/config")).unwrap();
        // Each would make the user's own git run something: a hook, a configured command
        // (`core.fsmonitor`, `core.hooksPath`, an alias), configuration read from elsewhere,
        // or a whole new repository.
        let r = "cd ../../../rw/repo &&";
        for attempt in [
            "echo x > .git/hooks/pre-commit",
            "echo x > .git/hooks/new-hook",
            "mkdir .git/hooks/sub",
            "echo x >> .git/config",
            "mv .git/config .git/config.old",
            "echo x > .git/config.worktree",
            "echo x > .git/commondir",
            "echo x > .git/info/attributes",
            "echo x > .GIT/CONFIG",
            "echo x > .Git/Hooks/post-checkout",
            "echo x > .git/modules/m/config",
            "echo x > .git/modules/m/hooks/post-merge",
            "echo x > .git/worktrees/w/commondir",
            "echo x > .git/worktrees/w/config.worktree",
            "mv .git .git.old",
            "mkdir -p sub/.git",
            "mkdir -p sub/.GIT",
            "echo 'gitdir: ../elsewhere' > sub.git && mkdir s && mv sub.git s/.git",
            "echo 'gitdir: ../elsewhere' > .git2 && mkdir t && ln .git2 t/.git",
            "ln -s ../elsewhere .git2l && mkdir u && mv .git2l u/.git",
            "git init -q nested",
            // Through another name for the same file or folder.
            "ln .git/config cfg",
            "ln -s .git g && echo x > g/config",
            // A prepared git folder moved into place, or the one there moved away (the
            // kernel checks only a moved folder's own path, not what's inside it).
            "mv .git/modules/m .git/modules/m.old",
            "mkdir stage-m && echo x > stage-m/config && mv stage-m .git/modules/n",
            "mkdir .git/modules/n",
            "mv .git/worktrees/w .git/worktrees/w.old",
            "mkdir stage-w && echo x > stage-w/commondir && mv stage-w .git/worktrees/v",
            "mv .git/modules .git/modules.old",
            "mv .git/worktrees .git/worktrees.old",
            "mv .git/info .git/info.old",
            "mkdir stage-i && echo x > stage-i/attributes && mv stage-i .GIT/modules/m/Info",
            // Last: it removes what it may (objects, refs) before reaching what it may not.
            "rm -rf .git",
        ] {
            h.denied(&format!("{r} {attempt}")).await;
        }
        // Hard links do work elsewhere, so the guard is what refused the one above.
        let (exit, output) = h.run(&format!("{r} ln plain.txt plain2.txt")).await;
        assert_eq!(exit, Exit::Code(0), "{output}");
        assert_eq!(std::fs::read(repo.join(".git/config")).unwrap(), config);
        for kept in [
            ".git/hooks",
            ".git/info",
            ".git/modules/m/config",
            ".git/worktrees/w",
        ] {
            assert!(repo.join(kept).exists(), "{kept}");
        }
        for planted in [
            ".git/hooks/pre-commit",
            ".git/config.worktree",
            ".git/commondir",
            ".git/info/attributes",
            ".git/modules/n",
            ".git/modules/m/info",
            ".git/worktrees/v",
            "cfg",
            "sub/.git",
            "s/.git",
            "nested/.git",
        ] {
            assert!(!repo.join(planted).exists(), "{planted}");
        }

        // Everyday git still works (in a fresh repository: the one above lost its objects):
        // commit, a branch named like a guarded file, switch, merge.
        std::fs::remove_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        git(&["init", "-q"]);
        let (exit, output) = h
            .run(&format!(
                "{r} export GIT_AUTHOR_NAME=a GIT_AUTHOR_EMAIL=a@b GIT_COMMITTER_NAME=a \
                 GIT_COMMITTER_EMAIL=a@b && echo one > f.txt && git add f.txt && \
                 git commit -qm one && git switch -qc config && echo two >> f.txt && \
                 git commit -qam two && git switch -q main && git merge -q config && \
                 git log --format=%s"
            ))
            .await;
        assert_eq!(exit, Exit::Code(0), "{output}");
        assert_eq!(
            output.lines().collect::<Vec<_>>(),
            ["two", "one"],
            "{output}"
        );
        // The workspace isn't guarded: repositories can be made there.
        let (exit, output) = h
            .run("git init -q here && echo x >> here/.git/config")
            .await;
        assert_eq!(exit, Exit::Code(0), "{output}");
    }

    /// Work inside a submodule (commit, branch, pack) writes in its git folder under
    /// `.git/modules/`, where folders are guarded: what git makes there must stay allowed.
    #[tokio::test]
    async fn submodules_in_granted_folders_still_work() {
        let h = Host::new();
        let rw = h.base.join("rw");
        let git = |dir: &str, args: &[&str]| {
            let out = Command::new("git")
                .args([
                    "-c",
                    "init.defaultBranch=main",
                    "-c",
                    "user.name=a",
                    "-c",
                    "user.email=a@b",
                    "-c",
                    "protocol.file.allow=always",
                ])
                .args(args)
                .current_dir(rw.join(dir))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        for dir in ["lib", "app"] {
            std::fs::create_dir_all(rw.join(dir)).unwrap();
            git(dir, &["init", "-q"]);
            git(dir, &["commit", "-q", "--allow-empty", "-m", "start"]);
        }
        git("app", &["submodule", "add", "-q", "../lib", "lib"]);
        git("app", &["commit", "-qm", "add lib"]);
        let (exit, output) = h
            .run(
                "cd ../../../rw/app && export GIT_AUTHOR_NAME=a GIT_AUTHOR_EMAIL=a@b \
                 GIT_COMMITTER_NAME=a GIT_COMMITTER_EMAIL=a@b && cd lib && \
                 git switch -qc feature/one && echo one > f.txt && git add f.txt && \
                 git commit -qm one && git gc -q && cd .. && git add lib && \
                 git commit -qm 'bump lib' && git status --short && git log --format=%s -1",
            )
            .await;
        assert_eq!(exit, Exit::Code(0), "{output}");
        assert_eq!(output.lines().last(), Some("bump lib"), "{output}");
    }

    #[test]
    fn the_repository_guard_names_no_path_and_comes_last() {
        let policy = SandboxPolicy::for_run(
            Path::new("/base/ws"),
            [("/base/rw \"q\"".into(), true), ("/base/ro".into(), false)],
            vec!["/base/data".into()],
        );
        let profile = Profile::build(&policy);
        assert!(!profile.text.contains("/base"), "{}", profile.text);
        let params: BTreeMap<_, _> = profile.params.iter().cloned().collect();
        assert_eq!(params["G0"], PathBuf::from("/base/rw \"q\""));
        assert!(
            !params.contains_key("G1"),
            "only read-write granted folders"
        );
        // After every rule that allows writes, so it decides.
        let guard = profile.text.find("(subpath (param \"G0\"))").unwrap();
        let last_allow = profile.text.rfind("(allow file-read* file-write*").unwrap();
        assert!(last_allow < guard, "{}", profile.text);
        let deny = profile.text[..guard].rfind("(deny file-write*").unwrap();
        assert!(last_allow < deny, "{}", profile.text);
        // None without read-write grants.
        let none = Profile::build(&SandboxPolicy::for_run(Path::new("/ws"), [], vec![]));
        assert!(!none.text.contains("Gg][Ii][Tt]"));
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

    /// Git runs and reads its settings: Apple's (its shim checks Xcode's license record and
    /// the developer folder `xcode-select` chose) and, where installed, Homebrew's (it stops
    /// when it can't read its system-wide `gitconfig`).
    #[tokio::test]
    async fn git_runs() {
        let h = Host::new();
        for git in [
            "/usr/bin/git",
            "/opt/homebrew/bin/git",
            "/usr/local/bin/git",
        ] {
            if !Path::new(git).is_file() {
                continue;
            }
            let (exit, output) = h
                .run(&format!(
                    "{git} --version && {git} config --list >/dev/null && echo read"
                ))
                .await;
            assert_eq!(exit, Exit::Code(0), "{git}: {output}");
            assert!(
                output.contains("git version") && output.trim_end().ends_with("read"),
                "{git}: {output}"
            );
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
    fn only_a_missing_sandbox_exec_is_unavailable() {
        assert!(matches!(
            probe_with(Path::new("/nonexistent/sandbox-exec")),
            Probe::Unavailable { .. }
        ));
        // A stand-in that runs the deny-all test command instead of stopping it.
        let Probe::Failed { reason } = probe_with(Path::new("/usr/bin/true")) else {
            panic!("a sandbox that doesn't stop a command must be Failed");
        };
        assert!(reason.contains("didn't stop a test command"), "{reason}");
    }

    #[test]
    fn probe_reports_enforced() {
        assert_eq!(Seatbelt.probe(), Probe::Enforced);
        assert_eq!(Seatbelt.name(), "seatbelt");
        assert!(Seatbelt.probe_network());
    }

    /// Only Seatbelt's refusal passes the check. Loopback stands in for the local network, so
    /// that nothing leaves this computer when the sandbox is open.
    #[test]
    fn the_private_network_check_takes_only_the_sandboxs_refusal() {
        let under = |profile: &'static str| {
            move |launch: &mut Launch| {
                let program = std::mem::replace(&mut launch.program, SANDBOX_EXEC.into());
                let mut args: Vec<OsString> = ["-p", profile, "--"].map(OsString::from).into();
                args.push(program.into());
                args.append(&mut launch.args);
                launch.args = args;
                Ok(())
            }
        };
        const OPEN: &str = "(version 1)\n(allow default)\n";
        const CLOSED: &str = "(version 1)\n(allow default)\n(deny network*)\n";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(target) = listener.local_addr().unwrap() else {
            panic!("not IPv4");
        };
        let e = refuses(target, under(OPEN)).unwrap_err();
        assert!(e.contains("could be reached"), "{e}");
        assert_eq!(refuses(target, under(CLOSED)), Ok(()));
        // Nothing listens on port 1: the connection fails, but not because of the sandbox.
        let nobody = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1);
        let e = refuses(nobody, under(OPEN)).unwrap_err();
        assert!(e.contains("Connection refused"), "{e}");
        assert_eq!(refuses(nobody, under(CLOSED)), Ok(()));
        // The address the check uses is what it says.
        assert_eq!(address_kind((*PRIVATE.ip()).into()), AddressKind::Private);
    }

    #[test]
    fn a_proxy_opens_one_loopback_port_and_the_tls_services() {
        let id = CommandId::new();
        let mut policy = SandboxPolicy {
            read: vec![],
            read_write: vec![],
            deny: vec![],
            guard_repos: vec![],
            network: Network::Proxy { port: 4567, id },
            local_ports: Vec::new(),
        };
        let proxied = Profile::build(&policy);
        assert!(
            proxied
                .text
                .contains(r#"(allow network-outbound (remote ip "localhost:4567"))"#),
            "{}",
            proxied.text
        );
        assert_eq!(
            proxied.text.matches("(allow network").count(),
            1,
            "{}",
            proxied.text
        );
        assert!(proxied.text.contains("com.apple.trustd.agent"));
        // The command's mark, and no other command's.
        let mark = |id: CommandId| format!(r#"(global-name "{}")"#, id.service());
        assert!(proxied.text.contains(&mark(id)), "{}", proxied.text);
        assert!(!proxied.text.contains(&mark(CommandId::new())));
        policy.local_ports = vec![5432, 6379];
        let local = Profile::build(&policy);
        for port in [4567, 5432, 6379] {
            assert!(
                local.text.contains(&format!(
                    r#"(allow network-outbound (remote ip "localhost:{port}"))"#
                )),
                "{}",
                local.text
            );
        }
        assert_eq!(local.text.matches("(allow network").count(), 3);
        // Without a proxy (network off), local ports aren't opened either.
        policy.network = Network::Blocked;
        let blocked = Profile::build(&policy);
        assert!(!blocked.text.contains("network-outbound") && !blocked.text.contains("trustd"));
    }

    mod network {
        use super::*;
        use crate::sandbox::proxy::tests::{origin, FakeUpstream, TableGate};
        use crate::sandbox::proxy::{Proxy, SystemUpstream};
        use std::collections::HashMap;
        use std::net::{IpAddr, Ipv4Addr};

        async fn proxied(h: &Host, gate: TableGate) -> (Proxy, SandboxPolicy) {
            let upstream = FakeUpstream(HashMap::from([(
                "allowed.test",
                vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            )]));
            let proxy = Proxy::start(Arc::new(gate), Arc::new(upstream))
                .await
                .unwrap();
            let mut policy = h.policy();
            policy.network = proxy.network();
            (proxy, policy)
        }

        #[tokio::test]
        async fn commands_reach_the_network_only_through_the_proxy() {
            let h = Host::new();
            let http = origin(true).await;
            let echo = origin(false).await;
            let (proxy, policy) = proxied(&h, TableGate::new(vec![("allowed.test", Ok(()))])).await;
            // Through the proxy: curl reads the proxy from the environment.
            let (exit, out) = h
                .run_with(
                    &format!("curl -sS http://allowed.test:{http}/hello"),
                    &policy,
                )
                .await;
            assert_eq!(exit, Exit::Code(0), "{out}");
            assert!(out.contains("GET /hello HTTP/1.1"), "{out}");
            // Through a tunnel, as HTTPS goes.
            let (exit, out) = h
                .run_with(
                    &format!("curl -sS --proxytunnel http://allowed.test:{http}/tunnel"),
                    &policy,
                )
                .await;
            assert_eq!(exit, Exit::Code(0), "{out}");
            assert!(out.contains("GET /tunnel HTTP/1.1"), "{out}");
            // Not allowed: the proxy says why.
            let (_, out) = h.run_with("curl -sS -i http://denied.test/", &policy).await;
            assert!(
                out.contains("403") && out.contains("isn't on the allowed domains"),
                "{out}"
            );
            let (exit, out) = h.run_with("curl -sS https://denied.test/", &policy).await;
            assert_ne!(exit, Exit::Code(0), "{out}");
            assert!(out.contains("403"), "{out}");
            // Around the proxy, the sandbox refuses: another loopback port, the internet.
            h.denied_with(&format!("exec 3<>/dev/tcp/127.0.0.1/{echo}"), &policy)
                .await;
            h.denied_with("exec 3<>/dev/tcp/1.1.1.1/443", &policy).await;
            // No DNS either: names reach the proxy, not a resolver.
            let (exit, _) = h.run_with("exec 3<>/dev/tcp/example.com/80", &policy).await;
            assert_ne!(exit, Exit::Code(0));
            // A local port the user allowed is reached directly (as a database client
            // would); the others stay closed.
            let mut local = policy.clone();
            local.local_ports = vec![echo];
            let (exit, out) = h
                .run_with(
                    &format!("exec 3<>/dev/tcp/127.0.0.1/{echo} && echo OPEN"),
                    &local,
                )
                .await;
            assert_eq!(exit, Exit::Code(0), "{out}");
            assert!(out.contains("OPEN"), "{out}");
            h.denied_with(&format!("exec 3<>/dev/tcp/127.0.0.1/{http}"), &local)
                .await;
            let report = proxy.stop().await;
            let refused: Vec<String> = report.refused.iter().map(|(t, _)| t.to_string()).collect();
            assert_eq!(refused, ["denied.test:80", "denied.test:443"]);
            assert_eq!(report.reached.len(), 1, "{report:?}");
        }

        /// Only the command's own processes use its proxy: not this one, not another command,
        /// not a program in no sandbox or in a permissive one.
        #[tokio::test]
        async fn a_proxy_takes_connections_only_from_its_command() {
            let h = Host::new();
            let http = origin(true).await;
            let allowed = || TableGate::new(vec![("allowed.test", Ok(()))]);
            let (proxy, _) = proxied(&h, allowed()).await;
            let (other, mut others) = proxied(&h, allowed()).await;
            let get = |port: u16| {
                format!("/usr/bin/curl -sS -m 20 -x http://127.0.0.1:{port} http://allowed.test:{http}/x")
            };

            // Another command, even one allowed to connect to this port.
            others.local_ports = vec![proxy.port()];
            let (exit, out) = h.run_with(&get(other.port()), &others).await;
            assert_eq!(exit, Exit::Code(0), "control: {out}");
            let (exit, out) = h.run_with(&get(proxy.port()), &others).await;
            assert_ne!(exit, Exit::Code(0), "another command got through: {out}");
            assert!(!out.contains("GET /x"), "{out}");

            // Programs outside: no sandbox, and one that allows everything.
            for sandbox in [None, Some("(version 1)(allow default)")] {
                let mut command = match sandbox {
                    None => tokio::process::Command::new("/bin/sh"),
                    Some(profile) => {
                        let mut c = tokio::process::Command::new(SANDBOX_EXEC);
                        c.args(["-p", profile, "/bin/sh"]);
                        c
                    }
                };
                let out = command
                    .args(["-c", &get(proxy.port())])
                    .output()
                    .await
                    .unwrap();
                assert!(!out.status.success(), "{sandbox:?} got through: {out:?}");
                assert!(out.stdout.is_empty(), "{sandbox:?}: {out:?}");
            }
            assert_eq!(proxy.stop().await, Default::default());
        }

        /// Processes that end while they hold the connection don't make it a stranger's: an
        /// exiting one has lost its sandbox already.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_command_that_forks_on_its_connection_is_still_recognised() {
            let h = Host::new();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let SocketAddr::V4(proxy) = listener.local_addr().unwrap() else {
                panic!("an IPv4 listener");
            };
            let id = CommandId::new();
            let mut policy = h.policy();
            policy.network = Network::Proxy {
                port: proxy.port(),
                id,
            };
            let asked = tokio::task::spawn_blocking(move || {
                let (_stream, from) = listener.accept().unwrap();
                let SocketAddr::V4(from) = from else {
                    panic!("an IPv4 caller");
                };
                (0..100)
                    .map(|_| peer::classify(id, from, proxy))
                    .filter(|&c| c != Caller::Command)
                    .count()
            });
            let script = format!(
                "exec 3<>/dev/tcp/127.0.0.1/{}; while [ $SECONDS -lt 4 ]; do (:); done",
                proxy.port()
            );
            let (exit, out) = h.run_with(&script, &policy).await;
            assert_eq!(exit, Exit::Code(0), "{out}");
            assert_eq!(asked.await.unwrap(), 0, "taken for another program");
        }

        /// A daemon that left the command's process tree (a new session, its parents gone) is
        /// still the command's.
        #[tokio::test]
        async fn a_detached_daemon_uses_its_commands_proxy() {
            let h = Host::new();
            let http = origin(true).await;
            let (proxy, policy) = proxied(&h, TableGate::new(vec![("allowed.test", Ok(()))])).await;
            let script = format!(
                r#"/usr/bin/perl -MPOSIX -e '
                     exit 0 if fork; POSIX::setsid(); exit 0 if fork;
                     select(undef, undef, undef, 0.3);
                     open(STDOUT, ">", "daemon.tmp"); open(STDERR, ">&", STDOUT);
                     print getppid(), "\n"; $| = 1; print "";
                     system("/usr/bin/curl", "-sS", "-m", "20", "http://allowed.test:{http}/daemon");
                     rename("daemon.tmp", "daemon.txt");'
                   for i in $(seq 200); do [ -e daemon.txt ] && break; sleep 0.1; done
                   cat daemon.txt"#
            );
            let (exit, out) = h.run_with(&script, &policy).await;
            assert_eq!(exit, Exit::Code(0), "{out}");
            assert!(out.starts_with("1\n"), "it isn't detached: {out}");
            assert!(out.contains("GET /daemon HTTP/1.1"), "{out}");
            drop(proxy);
        }

        /// TLS through the proxy with macOS's curl (SecureTransport) and certificate checks.
        #[tokio::test]
        #[ignore = "needs the internet"]
        async fn live_https_works_through_the_proxy() {
            let h = Host::new();
            let proxy = Proxy::start(
                Arc::new(TableGate::new(vec![("example.com", Ok(()))])),
                Arc::new(SystemUpstream),
            )
            .await
            .unwrap();
            let mut policy = h.policy();
            policy.network = proxy.network();
            let (exit, out) = h
                .run_with(
                    "/usr/bin/curl -sS -o /dev/null -w '%{http_code}' https://example.com/",
                    &policy,
                )
                .await;
            assert_eq!((exit, out.trim()), (Exit::Code(0), "200"));
            let (exit, out) = h
                .run_with("/usr/bin/curl -sS https://www.example.com/", &policy)
                .await;
            assert_ne!(exit, Exit::Code(0), "{out}");
            drop(proxy);
        }
    }
}
