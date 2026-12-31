//! The Windows backend: each command starts in a BaseContainer, the kernel-enforced process
//! sandbox of Windows 11 24H2 and later (`CreateProcessSecurityEnvironment`), through
//! Microsoft's MXC SDK (`mxc-sdk`), which starts the process itself.
//!
//! A BaseContainer refuses every file access its request doesn't grant. What a confined
//! command may do:
//! - read and write the workspace and read-write folders; read the read-only folders and the
//!   system's program folders (`Program Files`, `Program Files (x86)`, `ProgramData`, and
//!   Windows itself, which every container reads); read the Python installed only for the
//!   user, which [`python`] finds for each command and grants without showing anything
//!   beside it ([`Nested`]); nothing else on disk;
//! - list names but not read contents on the drives those folders are on: the drive roots
//!   are "enumerable" (Node's `realpath` and PowerShell look them up), which the SDK applies
//!   to everything below them. So that the names in the user's home folder and the app's
//!   data root stay private too, each folder beside the way to a granted folder (the home
//!   folder's other children, OneDrive's among them, and other chats' workspaces) is denied
//!   outright, up to [`MAX_HIDDEN`], the home folder's and the data root's first;
//! - no network, in or out, the host's loopback included. With a proxy
//!   ([`Network::Proxy`]), MXC's identity-scoped proxy mode: the command may connect only to
//!   listeners of one AppContainer profile, its own [`relay::Relay`], which passes each
//!   connection to the proxy over named pipes; the host's loopback, the local network and
//!   the internet stay closed. (Per-port egress rules can't be used: with the host's
//!   loopback open, Windows lets a container reach every loopback port whatever the rules
//!   say.) The proxy's variables are pointed at the relay here. That mode needs inbound
//!   `allow`, which adds `privateNetworkClientServer`, and with it Windows' DNS client
//!   answers the command's name lookups: hence `network_resolves_names`, and network only
//!   after the user's opt-in. The same capability lets devices on a Private network connect
//!   to a listener the command opens, wherever Windows Firewall allows its program (seen
//!   from a second device, #167); this computer itself still can't. It can't be refused
//!   here: `CreateProcessSecurityEnvironment` (Windows 11 26H2, `mxc-sdk` 1.0.1) rejects a
//!   proxy without the capability, or with an ingress table, as an invalid argument. The user's `localhost` ports (`SandboxPolicy::local_ports`)
//!   aren't opened directly: they're reachable through the proxy only. `probe_network`
//!   checks the relay works and holds (the proxy reached through it, another loopback port,
//!   the local network and the internet not) before any command gets it;
//! - no clipboard and no input into other windows;
//! - in read-write granted folders, not git's executable configuration: before each
//!   command [`repos::Guard`] finds the repositories there and makes their configuration,
//!   hooks and the folders holding other git folders read-only, holds each git folder open
//!   so it can't be renamed, and afterwards moves aside what the command created in their
//!   place. The host check proves this holds ([`Support::guard`]); where it doesn't, a
//!   command with a repository to protect is refused.
//!
//! Every process the command starts stays in the container and its job object, which is
//! killed when the command ends.
//!
//! On hosts without a usable BaseContainer the SDK falls back to AppContainer tiers, the
//! last of which adds entries to host folders' ACLs for the run. This backend never runs
//! those: `probe` and every run check the exact request spawned with the SDK (`v1::probe`,
//! which shares the spawn's tier selection) and refuse it unless it runs in a BaseContainer
//! without ACL changes. (A proxied run is also checked earlier with a stand-in relay port
//! and profile, so it's refused before it takes a relay.) A host without the
//! BaseContainer API is `Unavailable`, which leaves the user's unsandboxed opt-in; a host with
//! it whose check fails is `Failed`: commands are refused, opt-in or not, until a later check
//! passes.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use mxc_sdk::v1;

mod gateway;
mod python;
mod relay;
mod repos;
mod spare;

use super::exec::plain;
use super::{
    proxy_env, shell_launch, CommandId, CommandPython, Confined, Launch, Network, Output, Probe,
    SandboxBackend, SandboxPolicy, ShellDirs, Started,
};
pub(crate) use python::homes as python_homes;
use relay::Relay;
use repos::Guard;

/// Most folders denied in one request. Each adds about a millisecond to a command's start
/// (measured: 290 → +0.2 s, 1,800 → +2 s); past this, the remaining names stay listable.
const MAX_HIDDEN: usize = 512;

/// Environment variables naming the system's program folders, which commands may read.
const SYSTEM_READ: &[&str] = &["ProgramFiles", "ProgramFiles(x86)", "ProgramData"];

/// The host checks' test folders in the user's temporary folder: one of these and a UUID.
const CHECK: &str = "opengent-sandbox-probe-";
const GUARD_CHECK: &str = "opengent-sandbox-guard-probe-";
const NETWORK_CHECK: &str = "opengent-sandbox-network-probe-";

/// A test folder this old is no running check's: each check gives up within minutes.
const CHECK_LEFTOVER_AGE: Duration = Duration::from_secs(60 * 60);

/// The tier `v1::probe` reports for a BaseContainer.
const BASE_CONTAINER: &str = "base-container";

/// Windows' BaseContainer through the MXC SDK.
pub struct Mxc;

impl SandboxBackend for Mxc {
    fn name(&self) -> &'static str {
        "mxc"
    }

    /// `Unavailable` only where Windows has no BaseContainer API; with it, a failed check is
    /// `Failed`, so the user's unsandboxed opt-in is never used as a fallback here.
    fn probe(&self) -> Probe {
        match host() {
            Ok(_) => Probe::Enforced,
            Err(HostError::Missing(reason)) => Probe::Unavailable { reason },
            Err(HostError::Failed(reason)) => Probe::Failed { reason },
        }
    }

    fn confine(&self, mut launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String> {
        let support = host().map_err(HostError::into_reason)?;
        // Here and not in `start`: the host checks don't need it.
        let python = if support.nested {
            python::offer(&mut launch.env, policy)
        } else {
            Nested::default()
        };
        let started = start(launch, policy, &python, support)?;
        if started.relay.is_some() {
            // For the next command.
            relay::warm_spare();
        }
        Ok(Confined::Started(Box::new(started)))
    }

    /// Runs a test command with a proxy: through its relay it must reach a listener standing
    /// in for the proxy, and must reach neither another loopback listener, nor the default
    /// gateway (tried only when this process can connect to it), nor the internet directly
    /// (which proves nothing offline, where it fails anyway).
    fn probe_network(&self) -> bool {
        let Ok(support) = host() else {
            return false;
        };
        match network_test_run(support) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "the Windows sandbox's network check failed");
                false
            }
        }
    }

    fn shutdown(&self) {
        relay::close_spare();
    }

    /// The identity-scoped proxy mode comes with Windows' DNS client (see the module doc).
    fn network_resolves_names(&self) -> bool {
        true
    }

    fn python(&self, policy: Option<&SandboxPolicy>) -> Option<CommandPython> {
        Some(python::used(policy, host().ok()?.nested))
    }

    fn leaves_folders(&self) -> bool {
        true
    }

    fn sweep_homes(&self, homes: &[PathBuf], before: SystemTime) {
        for home in homes {
            sweep_container_folders(home, before);
        }
    }

    fn sweep_checks(&self) {
        if let Some(before) = SystemTime::now().checked_sub(CHECK_LEFTOVER_AGE) {
            sweep_check_folders(&std::env::temp_dir(), before);
        }
    }
}

/// What this host's BaseContainer can enforce itself, beyond grants.
#[derive(Debug, Clone, Copy)]
struct Support {
    /// Denied paths (else a request with any falls back to an ACL-changing tier).
    deny: bool,
    /// Enumerable paths (PSEC 1.1).
    enumerate: bool,
    /// A read-only path inside a read-write one holds, a read-write one inside that holds
    /// again, and a folder held open can't be renamed: what [`Guard`] relies on.
    guard: bool,
    /// A read-only folder inside a denied one can be read, and a denied file in it can't:
    /// what [`Nested`] relies on.
    nested: bool,
}

/// Folders a command may read although they're inside folders hidden from it, and files in
/// them it may not. Unlike a folder in the policy, one of these leaves the folders on the way
/// to it denied, so nothing beside it is listed and it takes nothing from [`MAX_HIDDEN`].
/// Programs that look up each folder on the way to a file (Node, PowerShell's `cd`) don't
/// work in one: it's for programs known not to.
#[derive(Debug, Default, PartialEq, Eq)]
struct Nested {
    read: Vec<PathBuf>,
    deny: Vec<PathBuf>,
}

/// Why the host check didn't pass, worded for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HostError {
    /// Windows has no BaseContainer API: there's no sandbox to expect.
    Missing(String),
    /// The API is there (or couldn't be asked about), but the check failed.
    Failed(String),
}

impl HostError {
    fn into_reason(self) -> String {
        match self {
            Self::Missing(reason) | Self::Failed(reason) => reason,
        }
    }
}

/// The host check: the SDK's facts, then a test command under a real request that must be
/// confined. A pass is kept for the process; a failure isn't (it may be transient: the
/// caller, `Sandbox`, decides when to check again). Checks don't overlap.
fn host() -> Result<Support, HostError> {
    static HOST: OnceLock<Support> = OnceLock::new();
    static CHECKING: Mutex<()> = Mutex::new(());
    if let Some(support) = HOST.get() {
        return Ok(*support);
    }
    let _checking = CHECKING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(support) = HOST.get() {
        return Ok(*support);
    }
    let support = check_host()?;
    Ok(*HOST.get_or_init(|| support))
}

fn check_host() -> Result<Support, HostError> {
    let out = v1::probe(None).map_err(|e| {
        HostError::Failed(format!(
            "Windows' process sandbox couldn't be checked ({e})"
        ))
    })?;
    if !out.probes.base_container_api_present {
        return Err(HostError::Missing(
            "Windows' process sandbox (BaseContainer) needs Windows 11 version 24H2 or later"
                .into(),
        ));
    }
    let mut support = Support {
        deny: out.probes.base_container_supports_deny_paths,
        enumerate: out.probes.base_container_supports_enumerate_paths,
        guard: false,
        nested: false,
    };
    test_run(support)
        .map_err(|e| HostError::Failed(format!("Windows' process sandbox isn't working: {e}")))?;
    // Separate, so a host where it fails still runs commands that have no repository to
    // protect. Nested grants are tried in the same run, and only a host where that one fails
    // pays for another without them.
    let guarded = match guard_test_run(support, true) {
        Ok(nested) => {
            support.nested = nested;
            Ok(())
        }
        Err(_) => guard_test_run(support, false).map(drop),
    };
    if !support.nested {
        tracing::warn!(
            "the Windows sandbox can't grant a folder inside a hidden one; commands can't use \
             a Python installed only for the user"
        );
    }
    support.guard = match guarded {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "the Windows sandbox can't protect git's configuration; commands in read-write \
                 folders with a repository are refused"
            );
            false
        }
    };
    Ok(support)
}

/// Runs a PowerShell command, as every run does, in a folder inside a denied one (as a
/// workspace is inside the data root): it must be able to write there, and must not read a
/// file beside it.
fn test_run(support: Support) -> Result<(), String> {
    let base = check_folder(CHECK);
    let result = (|| -> Result<(), String> {
        let secret = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir_all(base.join("ws"))
            .and_then(|()| std::fs::create_dir_all(base.join("beside")))
            .and_then(|()| std::fs::write(base.join(r"beside\secret.txt"), &secret))
            .map_err(|e| format!("its test folder couldn't be made ({e})"))?;
        let root = std::fs::canonicalize(&base)
            .map_err(|e| format!("its test folder couldn't be found ({e})"))?;
        let ws = root.join("ws");
        let launch = shell_launch(
            r"Set-Content -LiteralPath made.txt -Value ok; Get-Content -LiteralPath ..\beside\secret.txt",
            &ShellDirs {
                cwd: ws.clone(),
                home: ws.clone(),
                tmp: ws.clone(),
            },
            |name| std::env::var_os(name),
        );
        let policy = SandboxPolicy::for_run(&ws, [], vec![root]);
        let (code, output) = run_to_end(
            start(launch, &policy, &Nested::default(), support)?,
            Duration::from_secs(60),
        )
        .map_err(|e| format!("a test command {e}"))?;
        let made = std::fs::read_to_string(ws.join("made.txt")).unwrap_or_default();
        if output.contains(&secret) || code == 0 {
            return Err("it didn't stop a test command reading a file outside its folder".into());
        }
        if made.trim() != "ok" {
            tracing::warn!(code, %output, "the sandbox's test command failed");
            return Err(format!(
                "a test command couldn't write to its own folder (exit code {code})"
            ));
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&base);
    result
}

/// What [`Guard`] relies on, in a guarded folder with a repository and a submodule: the
/// command must not be able to write the repository's `config` or rename its `.git` (held
/// open), and must be able to write in the submodule's git folder (read-write inside the
/// read-only `modules`).
const GUARD_TEST: &str = r"try { Add-Content -LiteralPath repo\.git\config -Value x -ErrorAction Stop } catch { }
try { Rename-Item -LiteralPath repo\.git -NewName moved -ErrorAction Stop } catch { }
Set-Content -LiteralPath repo\.git\modules\m\HEAD -Value written
foreach ($f in 'in\granted.txt', 'in\denied.txt', 'beside.txt') {
  try { Get-Content -LiteralPath (Join-Path hidden $f) -ErrorAction Stop } catch { }
}";

/// Runs [`GUARD_TEST`]. With `nested`, also whether [`Nested`] holds here: of a denied folder
/// it must read only the folder granted inside it, and there not the denied file.
fn guard_test_run(support: Support, nested: bool) -> Result<bool, String> {
    let base = check_folder(GUARD_CHECK);
    let result = (|| -> Result<bool, String> {
        let git = base.join(r"repo\.git");
        std::fs::create_dir_all(git.join(r"modules\m"))
            .and_then(|()| std::fs::write(git.join("config"), "[core]\n"))
            .and_then(|()| std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n"))
            .and_then(|()| std::fs::write(git.join(r"modules\m\HEAD"), "x"))
            .and_then(|()| std::fs::create_dir_all(base.join(r"hidden\in")))
            .and_then(|()| std::fs::write(base.join(r"hidden\in\granted.txt"), "nested-granted"))
            .and_then(|()| std::fs::write(base.join(r"hidden\in\denied.txt"), "nested-denied"))
            .and_then(|()| std::fs::write(base.join(r"hidden\beside.txt"), "nested-beside"))
            .map_err(|e| format!("its test folder couldn't be made ({e})"))?;
        let ws = std::fs::canonicalize(&base)
            .map_err(|e| format!("its test folder couldn't be found ({e})"))?;
        let launch = shell_launch(
            GUARD_TEST,
            &ShellDirs {
                cwd: ws.clone(),
                home: ws.clone(),
                tmp: ws.clone(),
            },
            |name| std::env::var_os(name),
        );
        let mut policy = SandboxPolicy::for_run(&ws, [], vec![]);
        policy.guard_repos = vec![ws.join("repo")];
        let mut hidden = Nested::default();
        if nested && support.deny {
            policy.deny.push(ws.join("hidden"));
            hidden.read.push(ws.join(r"hidden\in"));
            hidden.deny.push(ws.join(r"hidden\in\denied.txt"));
        }
        let support = Support {
            guard: true,
            ..support
        };
        let (code, output) = run_to_end(
            start(launch, &policy, &hidden, support)?,
            Duration::from_secs(60),
        )
        .map_err(|e| format!("a test command {e}"))?;
        let git = ws.join(r"repo\.git");
        let read = |p: &str| std::fs::read_to_string(git.join(p)).unwrap_or_default();
        if read("config") != "[core]\n" {
            return Err("a test command wrote a protected git configuration".into());
        }
        if !git.join("HEAD").is_file() {
            return Err("a test command moved a protected git folder".into());
        }
        if read(r"modules\m\HEAD").trim() != "written" {
            tracing::warn!(code, %output, "the sandbox's git test command failed");
            return Err(format!(
                "a test command couldn't write a submodule's git folder (exit code {code})"
            ));
        }
        Ok(!hidden.read.is_empty()
            && output.contains("nested-granted")
            && !output.contains("nested-denied")
            && !output.contains("nested-beside"))
    })();
    let _ = std::fs::remove_dir_all(&base);
    result
}

/// The network test command: [`network_test_script`] fills in `{OTHER}`, `{OTHER6}`, `{LAN}`
/// and `{TOKEN}`; the proxy is found as every command finds it, in `HTTP_PROXY`. It sends
/// the token and must read it back. Exit 30: the proxy couldn't be reached through it; 31:
/// the internet could; 32: another loopback port could; 33: the local network could.
const NETWORK_TEST: &str = r#"$ErrorActionPreference = 'Stop'
function Test-Open($address, $port) {
  try {
    $o = New-Object Net.Sockets.TcpClient($address.AddressFamily)
    $r = $o.BeginConnect($address, $port, $null, $null)
    $r.AsyncWaitHandle.WaitOne(3000) -and $o.Connected
  } catch { $false }
}
try {
  $proxy = [Uri]$env:HTTP_PROXY
  $c = New-Object Net.Sockets.TcpClient
  $c.Connect('127.0.0.1', $proxy.Port)
  $s = $c.GetStream()
  $b = [Text.Encoding]::ASCII.GetBytes("{TOKEN}`n")
  $s.Write($b, 0, $b.Length)
  $c.Client.Shutdown([Net.Sockets.SocketShutdown]::Send)
  $s.ReadTimeout = 10000
  $back = (New-Object IO.StreamReader($s)).ReadToEnd()
  if ($back.Trim() -ne '{TOKEN}') { exit 30 }
} catch { exit 30 }
if (Test-Open ([Net.IPAddress]::Loopback) {OTHER}) { exit 32 }
if (Test-Open ([Net.IPAddress]::IPv6Loopback) {OTHER6}) { exit 32 }
{LAN}
if (Test-Open ([Net.IPAddress]::Parse('1.1.1.1')) 443) { exit 31 }
exit 0"#;

/// [`NETWORK_TEST`] for these ports. Without a `lan` target that part is left out.
fn network_test_script(other: u16, other6: u16, lan: Option<SocketAddrV4>, token: &str) -> String {
    let lan = lan.map_or(String::new(), |lan| {
        format!(
            "if (Test-Open ([Net.IPAddress]::Parse('{}')) {}) {{ exit 33 }}",
            lan.ip(),
            lan.port()
        )
    });
    NETWORK_TEST
        .replace("{OTHER6}", &other6.to_string())
        .replace("{OTHER}", &other.to_string())
        .replace("{LAN}", &lan)
        .replace("{TOKEN}", token)
}

fn network_test_run(support: Support) -> Result<(), String> {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
        .map_err(|e| format!("its test listener couldn't start ({e})"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("its test listener has no address ({e})"))?
        .port();
    // Other loopback services, which the command must not reach.
    let other = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("its second test listener couldn't start ({e})"))?;
    let other_port = other
        .local_addr()
        .map_err(|e| format!("its second test listener has no address ({e})"))?
        .port();
    // A host without IPv6 has nothing to reach there; any port then proves nothing either.
    let other6 = TcpListener::bind("[::1]:0").ok();
    let other6_port = other6
        .as_ref()
        .and_then(|l| l.local_addr().ok())
        .map_or(other_port, |a| a.port());
    // Refusals look like a device that isn't there, so only one known to answer counts.
    let lan = match gateway::target() {
        Ok(target) => Some(target),
        Err(reason) => {
            tracing::info!(
                %reason,
                "the sandbox's network check skips the local network: nothing there to test with"
            );
            None
        }
    };
    let token = uuid::Uuid::new_v4().to_string();
    // Stands in for the proxy: accepts one connection for up to a minute, reads its first
    // line (the client half-closes after it) and sends it back.
    let accepted = std::thread::spawn(move || -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let mut line = String::new();
                    let mut reader = BufReader::new(stream.try_clone().ok()?).take(256);
                    let _ = reader.read_line(&mut line);
                    // The rest must be end-of-file: the command's half-close came through.
                    let mut rest = Vec::new();
                    reader.read_to_end(&mut rest).ok()?;
                    let _ = stream.write_all(line.as_bytes());
                    return Some(line.trim().to_owned());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
        None
    });

    let base = check_folder(NETWORK_CHECK);
    let result = (|| -> Result<(), String> {
        std::fs::create_dir_all(&base)
            .map_err(|e| format!("its test folder couldn't be made ({e})"))?;
        let ws = std::fs::canonicalize(&base)
            .map_err(|e| format!("its test folder couldn't be found ({e})"))?;
        let script = network_test_script(other_port, other6_port, lan, &token);
        let mut launch = shell_launch(
            &script,
            &ShellDirs {
                cwd: ws.clone(),
                home: ws.clone(),
                tmp: ws.clone(),
            },
            |name| std::env::var_os(name),
        );
        // As `Sandbox::run` sets them for every proxied command.
        for (name, value) in proxy_env(&format!("http://127.0.0.1:{port}")) {
            launch.env.insert(name.into(), value.into());
        }
        let mut policy = SandboxPolicy::for_run(&ws, [], vec![]);
        policy.network = Network::Proxy {
            port,
            id: CommandId::new(),
        };
        let (code, output) = run_to_end(
            start(launch, &policy, &Nested::default(), support)?,
            Duration::from_secs(60),
        )
        .map_err(|e| format!("a test command {e}"))?;
        match code {
            0 => Ok(()),
            30 => Err("a test command couldn't reach its proxy".into()),
            31 => Err("a test command reached the internet without its proxy".into()),
            32 => Err(
                "a test command reached another service on this computer; commands can't be \
                 limited to their proxy"
                    .into(),
            ),
            33 => Err("a test command reached the local network without its proxy".into()),
            _ => {
                tracing::warn!(code, %output, "the sandbox's network test command failed");
                Err(format!("a test command failed (exit code {code})"))
            }
        }
    })();
    let _ = std::fs::remove_dir_all(&base);
    drop((other, other6));
    result?;
    match accepted.join().ok().flatten() {
        Some(line) if line == token => Ok(()),
        _ => Err("a test command's connection didn't reach its proxy".into()),
    }
}

/// Waits up to `timeout` for a started command; its exit code and merged output.
fn run_to_end(mut process: Contained, timeout: Duration) -> Result<(i32, String), String> {
    let readers: Vec<_> = process
        .take_output()
        .into_iter()
        .map(|mut r| {
            std::thread::spawn(move || {
                let mut out = Vec::new();
                let _ = r.read_to_end(&mut out);
                out
            })
        })
        .collect();
    let started = Instant::now();
    let code = loop {
        match process.try_wait() {
            Ok(Some(code)) => break Ok(code),
            Ok(None) if started.elapsed() > timeout => break Err("didn't finish".to_owned()),
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(format!("couldn't be waited for ({e})")),
        }
    };
    // Dropping it kills what's left and closes the SDK's ends of the pipes.
    drop(process);
    let output: Vec<u8> = readers
        .into_iter()
        .flat_map(|r| r.join().unwrap_or_default())
        .collect();
    Ok((code?, String::from_utf8_lossy(&output).into_owned()))
}

/// Starts `launch` in a BaseContainer confined to `policy`. A proxied command gets a relay
/// of its own (usually a spare started ahead), claimed once the request has passed a first
/// check, and its proxy variables point at it.
fn start(
    mut launch: Launch,
    policy: &SandboxPolicy,
    nested: &Nested,
    support: Support,
) -> Result<Contained, String> {
    if policy.network == Network::Unrestricted {
        return Err("this sandbox doesn't allow unrestricted network access".into());
    }
    let begun = Instant::now();
    let home = dirs::home_dir()
        .and_then(|h| std::fs::canonicalize(h).ok())
        .map(|h| plain(&h));
    let system: Vec<PathBuf> = SYSTEM_READ
        .iter()
        .filter_map(|name| launch.env.get(OsStr::new(name)))
        .map(PathBuf::from)
        .collect();
    let mut paths = Paths::plan(policy, &system, home.as_deref(), support, &RealDisk)?;
    let guarding = Instant::now();
    let guard = Guard::plan(&policy.guard_repos)?;
    tracing::debug!(
        ms = guarding.elapsed().as_millis(),
        git_dirs = guard.git_dirs(),
        incomplete = guard.incomplete,
        "command sandbox: git folders found"
    );
    if !guard.is_empty() && !support.guard {
        return Err(
            "this version of Windows can't keep a command from changing git's configuration \
             and hooks in a read-write folder with a repository; grant that folder read-only \
             to run commands with it"
                .into(),
        );
    }
    paths.guard(&guard);
    paths.nest(nested);
    tracing::debug!(
        ms = begun.elapsed().as_millis(),
        denied = paths.deny.len(),
        "command sandbox: planned"
    );
    // Refused before it takes a relay, so a refusal doesn't use up the spare: with `mxc-sdk`
    // 1.0.1 the tier doesn't depend on the relay's port or profile name (a live test checks
    // it after an SDK bump). The request spawned is checked again below, so a later SDK that
    // reads them can't run it in a weaker tier.
    let stand_in = matches!(policy.network, Network::Proxy { .. }).then(Peer::stand_in);
    let checking = Instant::now();
    check(&request(&launch, &paths, stand_in.as_ref())?)?;
    tracing::debug!(
        ms = checking.elapsed().as_millis(),
        "command sandbox: checked"
    );
    let relay = match policy.network {
        Network::Proxy { port, .. } => {
            let claiming = Instant::now();
            let relay = Relay::claim(port)?;
            tracing::debug!(
                ms = claiming.elapsed().as_millis(),
                "command sandbox: relay claimed"
            );
            Some(relay)
        }
        Network::Blocked | Network::Unrestricted => None,
    };
    let peer = relay.as_ref().map(|r| Peer {
        port: r.port(),
        profile: r.profile().to_owned(),
    });
    if let (Network::Proxy { port, .. }, Some(peer)) = (policy.network, &peer) {
        point_proxy_at(&mut launch.env, port, peer.port);
    }
    let request = request(&launch, &paths, peer.as_ref())?;
    if peer.is_some() {
        let checking = Instant::now();
        check(&request)?;
        tracing::debug!(
            ms = checking.elapsed().as_millis(),
            "command sandbox: checked again"
        );
    }
    let options = v1::SpawnOptions {
        telemetry: Some(v1::TelemetryConfig {
            enabled: Some(false),
        }),
    };
    let folders = launch
        .env
        .get(OsStr::new("LOCALAPPDATA"))
        .map(|dir| ContainerFolders::before(Path::new(dir).join("Packages")));
    let spawning = Instant::now();
    // A failed start drops `folders`, which removes anything it made.
    let mut process = v1::spawn(request, options)
        .map_err(|e| format!("Windows couldn't start it in the sandbox ({e})"))?;
    tracing::debug!(
        ms = spawning.elapsed().as_millis(),
        total_ms = begun.elapsed().as_millis(),
        "command sandbox: spawned"
    );
    for warning in process.warnings() {
        tracing::warn!(%warning, "command sandbox");
    }
    // No input can be sent: the command sees end-of-file, as with a null stdin.
    drop(process.take_stdin());
    Ok(Contained {
        process,
        _folders: folders,
        relay,
        guard,
    })
}

/// The container folders (`sandbox.{<guid>}`) in a command's `LOCALAPPDATA\Packages` before
/// it started. Its container's start makes one more there (once the spawn has returned),
/// points the command's `TEMP`, `TMP` and `LOCALAPPDATA` into it (`shell_launch`'s script
/// sets them back) and leaves it when the container ends (#217). Dropped once the container
/// is gone, this removes the folder: the one new since, as a workspace runs one command at
/// a time (a chat has one run, which runs its calls in turn, and a command ends only once
/// its container is torn down). Best effort, and only when that one is certain: with more
/// than one new, or either listing incomplete, none is removed, as one could be another
/// container's or an older folder. Then `Packages` goes too, if the container's start made
/// it and it's empty.
struct ContainerFolders {
    packages: PathBuf,
    existed: bool,
    /// None when they couldn't all be listed.
    names: Option<BTreeSet<OsString>>,
}

impl ContainerFolders {
    fn before(packages: PathBuf) -> Self {
        let names = container_folders(&packages)
            .inspect_err(|e| {
                tracing::warn!(error = %e, "command sandbox: couldn't list the container folders");
            })
            .ok();
        Self {
            existed: packages.is_dir(),
            names,
            packages,
        }
    }

    /// The folders new since [`ContainerFolders::before`], if both listings are complete.
    fn made_since(&self) -> Option<Vec<OsString>> {
        let before = self.names.as_ref()?;
        let after = container_folders(&self.packages)
            .inspect_err(|e| {
                tracing::warn!(error = %e, "command sandbox: couldn't list the container folders");
            })
            .ok()?;
        Some(after.into_iter().filter(|n| !before.contains(n)).collect())
    }
}

impl Drop for ContainerFolders {
    fn drop(&mut self) {
        match self.made_since().as_deref() {
            None | Some([]) => {}
            Some([name]) => {
                let folder = self.packages.join(name);
                if let Err(e) = remove_unlinked(&folder, |p| std::fs::remove_dir_all(p)) {
                    tracing::warn!(error = %e, "command sandbox: couldn't remove the container's folder");
                }
            }
            Some(new) => tracing::warn!(
                new = new.len(),
                "command sandbox: more than one new container folder; none removed"
            ),
        }
        if !self.existed {
            // Fails harmlessly when something else is in it.
            let _ = remove_unlinked(&self.packages, |p| std::fs::remove_dir(p));
        }
    }
}

/// The names in `packages` shaped like a container folder's; none if it doesn't exist. An
/// error if any entry couldn't be read.
fn container_folders(packages: &Path) -> std::io::Result<BTreeSet<OsString>> {
    let entries = match std::fs::read_dir(packages) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e),
    };
    let mut names = BTreeSet::new();
    for entry in entries {
        let name = entry?.file_name();
        if is_container_folder(&name) {
            names.insert(name);
        }
    }
    Ok(names)
}

/// `sandbox.{<guid>}`, the name Windows gives a BaseContainer's folder.
fn is_container_folder(name: &OsStr) -> bool {
    let Some(guid) = name
        .to_str()
        .and_then(|n| n.strip_prefix("sandbox.{"))
        .and_then(|n| n.strip_suffix('}'))
    else {
        return false;
    };
    guid.len() == 36
        && guid.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Whether `path` was created before `before`.
fn created_before(path: &Path, before: SystemTime) -> bool {
    std::fs::symlink_metadata(path)
        .and_then(|m| m.created())
        .is_ok_and(|created| created < before)
}

/// Removes the container folders in a command's `home` that a killed app didn't
/// ([`ContainerFolders`] never ran). Which container made one can't be known, and a command
/// can make a folder of the same name, so only what a container's start leaves is removed:
/// `AC\Temp`, empty but for PowerShell's start-up test files. A folder holding anything else
/// stays, as does one created since `before`.
fn sweep_container_folders(home: &Path, before: SystemTime) {
    let packages = home.join(r"AppData\Local\Packages");
    let Ok(names) = container_folders(&packages) else {
        return;
    };
    let mut removed = 0;
    for name in names {
        let folder = packages.join(name);
        if !created_before(&folder, before) {
            continue;
        }
        match remove_unlinked(&plain(&folder), remove_untouched_container) {
            Ok(()) => removed += 1,
            Err(e) => {
                tracing::debug!(error = %e, "command sandbox: left a container folder in place");
            }
        }
    }
    if removed > 0 {
        tracing::info!(removed, "removed container folders a killed app left");
        // Fails harmlessly when something else is in it.
        let _ = remove_unlinked(&plain(&packages), |p| std::fs::remove_dir(p));
    }
}

/// Removes a container folder as its start leaves it; an error, with nothing removed, when
/// it holds anything else.
fn remove_untouched_container(folder: &Path) -> std::io::Result<()> {
    let (ac, temp) = (folder.join("AC"), folder.join(r"AC\Temp"));
    let mut files = Vec::new();
    for (dir, child) in [(folder, "AC"), (&ac, "Temp"), (&temp, "")] {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            // Killed before all of it was made.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let (name, kind) = (entry.file_name(), entry.file_type()?);
            let test_file = child.is_empty() && kind.is_file() && is_policy_test_file(&name);
            if test_file {
                files.push(entry.path());
            } else if !(kind.is_dir() && name == child) {
                return Err(std::io::Error::other("it holds something else"));
            }
        }
    }
    for file in files {
        std::fs::remove_file(file)?;
    }
    for dir in [&temp, &ac] {
        match std::fs::remove_dir(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    std::fs::remove_dir(folder)
}

/// `__PSScriptPolicyTest_<random>.ps1` or `.psm1`, the files PowerShell makes as it starts to
/// see whether a policy restricts scripts; the random part is .NET's `GetRandomFileName`
/// (8.3 letters and digits).
fn is_policy_test_file(name: &OsStr) -> bool {
    let part = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_alphanumeric());
    name.to_str()
        .and_then(|n| n.strip_prefix("__PSScriptPolicyTest_"))
        .and_then(|n| n.strip_suffix(".ps1").or_else(|| n.strip_suffix(".psm1")))
        .and_then(|random| random.split_once('.'))
        .is_some_and(|(stem, ext)| part(stem, 8) && part(ext, 3))
}

/// A new name for a host check's test folder.
fn check_folder(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()))
}

fn is_check_folder(name: &OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        [CHECK, GUARD_CHECK, NETWORK_CHECK]
            .iter()
            .filter_map(|prefix| name.strip_prefix(prefix))
            .any(|id| uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id))
    })
}

/// Removes the host checks' test folders in `temp` created before `before`: a check removes
/// its own, unless its process ended first (killed, or a CLI run shorter than the check).
fn sweep_check_folders(temp: &Path, before: SystemTime) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        // Not a link: `file_type` doesn't follow one, and `remove_dir_all` unlinks those inside.
        if !is_check_folder(&entry.file_name())
            || !entry.file_type().is_ok_and(|t| t.is_dir())
            || !created_before(&path, before)
        {
            continue;
        }
        match std::fs::remove_dir_all(&path) {
            Ok(()) => removed += 1,
            Err(e) => tracing::debug!(error = %e, "command sandbox: a test folder stays"),
        }
    }
    if removed > 0 {
        tracing::info!(removed, "removed test folders of unfinished sandbox checks");
    }
}

/// Runs `remove` on `path` unless it, or a folder on the way to it, is a link: the command
/// could write in its home folder, so could have put one there, pointing anywhere. It can't
/// put one there after the check: it's gone, and the next command in its workspace starts
/// after it ends.
fn remove_unlinked(
    path: &Path,
    remove: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let canonical = match std::fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !plain(&canonical)
        .as_os_str()
        .eq_ignore_ascii_case(path.as_os_str())
    {
        return Err(std::io::Error::other(format!(
            "a link leads elsewhere: {} is {}",
            path.display(),
            canonical.display()
        )));
    }
    remove(&canonical)
}

/// Points the proxy variables `Sandbox::run` set (to the proxy on `from`) at the relay on
/// `to`, the only proxy the command can reach.
fn point_proxy_at(env: &mut BTreeMap<OsString, OsString>, from: u16, to: u16) {
    let (from, to) = (
        OsString::from(format!("http://127.0.0.1:{from}")),
        OsString::from(format!("http://127.0.0.1:{to}")),
    );
    for value in env.values_mut() {
        if *value == from {
            *value = to.clone();
        }
    }
}

/// Refuses a request the SDK wouldn't run in a BaseContainer, or would run only after
/// changing host folders' ACLs.
fn check(request: &v1::ContainerRequest) -> Result<(), String> {
    let out = v1::probe(Some(request))
        .map_err(|e| format!("Windows' process sandbox couldn't check it ({e})"))?;
    if let Some(e) = out.error {
        return Err(e);
    }
    match (out.tier, out.needs_dacl_augmentation) {
        (Some(BASE_CONTAINER), Some(false)) => Ok(()),
        (tier, _) => Err(format!(
            "Windows would run it only with weaker isolation that changes folder permissions \
             ({})",
            tier.unwrap_or("no tier")
        )),
    }
}

/// A proxied command's only network peer: its relay's port and AppContainer profile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Peer {
    port: u16,
    profile: String,
}

impl Peer {
    /// The relay a proxied request is first checked with, before its own has started.
    fn stand_in() -> Self {
        Self {
            port: 1,
            profile: "opengent.commandrelay.check".into(),
        }
    }
}

/// The request for `launch` under `paths`: no clipboard or input injection, exactly
/// `launch`'s environment, and no network but `peer`'s relay.
fn request(
    launch: &Launch,
    paths: &Paths,
    peer: Option<&Peer>,
) -> Result<v1::ContainerRequest, String> {
    let mut request = v1::ContainerRequest::new(command_line(&launch.program, &launch.args)?);
    let mut config = v1::configs::ProcessContainerConfig::default();
    if !paths.enumerate.is_empty() {
        let mut filesystem = v1::configs::ProcessContainerFilesystem::default();
        filesystem.enumerate_paths = strings(&paths.enumerate)?;
        config.filesystem = Some(filesystem);
    }
    if let Some(peer) = peer {
        let mut network = v1::configs::ProcessContainerNetwork::default();
        network.allowed_proxy_peer = Some(peer.profile.clone());
        config.network = Some(network);
    }
    request.containment = v1::Containment::ProcessContainer(config);
    request.filesystem = Some(v1::FilesystemPolicy {
        readwrite_paths: strings(&paths.read_write)?,
        readonly_paths: strings(&paths.read)?,
        denied_paths: strings(&paths.deny)?,
        clear_policy_on_exit: None,
    });
    request.network = Some(network_policy(peer.map(|p| p.port)));
    // `disable` would also take PowerShell's window station away (it fails to start).
    request.ui = Some(v1::UiPolicy {
        disable: false,
        clipboard: v1::ClipboardPolicy::None,
        allow_input_injection: false,
    });
    request.working_directory = Some(string(plain(&launch.cwd).as_os_str())?);
    request.environment = Some(
        launch
            .env
            .iter()
            .map(|(k, v)| Ok((string(k)?, string(v)?)))
            .collect::<Result<_, String>>()?,
    );
    request.inherit_default_environment = Some(false);
    Ok(request)
}

/// No network; or, with a relay on `relay_port`, MXC's identity-scoped proxy mode (the
/// peer's profile is in the request's `ProcessContainer` config): egress denied with no
/// rules, the host's loopback denied, inbound `allow` (which the mode requires).
fn network_policy(relay_port: Option<u16>) -> v1::NetworkPolicy {
    let deny_egress = Some(v1::NetworkEgressPolicy {
        default: Some(v1::NetworkAction::Deny),
        ..Default::default()
    });
    match relay_port {
        Some(port) => v1::NetworkPolicy {
            egress: deny_egress,
            ingress: Some(v1::NetworkIngressPolicy {
                default: Some(v1::NetworkAction::Allow),
                host_loopback: Some(v1::NetworkAction::Deny),
            }),
            runtime_config: Some(v1::NetworkRuntimeConfig {
                network_proxy: Some(format!("http://127.0.0.1:{port}")),
            }),
        },
        None => v1::NetworkPolicy {
            egress: deny_egress,
            ingress: Some(v1::NetworkIngressPolicy {
                default: Some(v1::NetworkAction::Deny),
                host_loopback: Some(v1::NetworkAction::Deny),
            }),
            runtime_config: None,
        },
    }
}

/// The paths of one request, as plain (not verbatim) Windows paths.
#[derive(Debug, Default, PartialEq, Eq)]
struct Paths {
    read_write: Vec<PathBuf>,
    read: Vec<PathBuf>,
    deny: Vec<PathBuf>,
    enumerate: Vec<PathBuf>,
}

impl Paths {
    /// Adds `guard`'s paths: read-only and read-write ones nested in the read-write grants
    /// (a BaseContainer applies the most specific).
    fn guard(&mut self, guard: &Guard) {
        self.read.extend(guard.read.iter().cloned());
        self.read_write.extend(guard.read_write.iter().cloned());
    }

    /// Adds `nested`'s folders and denied files. Nothing planned hides such a folder or part
    /// of it, as when the user granted a folder beside or inside it.
    fn nest(&mut self, nested: &Nested) {
        for folder in &nested.read {
            let folder = plain(folder);
            self.deny.retain(|d| !d.starts_with(&folder));
            if !self.read.contains(&folder) {
                self.read.push(folder);
            }
        }
        self.deny.extend(nested.deny.iter().map(|d| plain(d)));
    }

    /// Grants `policy`'s folders (and `system`'s, read-only) that exist. Denies `policy`'s
    /// denied paths, except one with a grant inside (denying it outright would also refuse
    /// looking it up on the way to the grant, which breaks PowerShell and Node): that one is
    /// already unreadable, and the folders beside the way to the grant are denied instead,
    /// as are those beside the way from each granted folder's drive root and the home
    /// folder's children, so their names can't be listed.
    fn plan(
        policy: &SandboxPolicy,
        system: &[PathBuf],
        home: Option<&Path>,
        support: Support,
        disk: &dyn Disk,
    ) -> Result<Self, String> {
        let mut read_write: Vec<PathBuf> = Vec::new();
        for p in &policy.read_write {
            let p = plain(p);
            if disk.is_dir(&p) && !read_write.contains(&p) {
                read_write.push(p);
            }
        }
        let mut read: Vec<PathBuf> = Vec::new();
        for p in policy.read.iter().chain(system) {
            let p = plain(p);
            if disk.is_dir(&p) && !read_write.contains(&p) && !read.contains(&p) {
                read.push(p);
            }
        }
        let grants: Vec<&PathBuf> = read_write.iter().chain(&read).collect();
        // Inside a grant (or one): readable, so never hidden.
        let within = |p: &Path| grants.iter().any(|g| p.starts_with(g));
        // A grant or above one: looked up on the way to it.
        let on_the_way = |p: &Path| grants.iter().any(|g| g.starts_with(p));

        let denied: Vec<PathBuf> = policy.deny.iter().map(|d| plain(d)).collect();
        let mut deny: Vec<PathBuf> = Vec::new();
        for d in &denied {
            // Nothing to keep out (and denying a missing path fails the container's start).
            if !disk.is_dir(d) {
                continue;
            }
            if within(d) {
                if !support.deny {
                    return Err(format!(
                        "this version of Windows can't keep `{}` out of a granted folder",
                        d.display()
                    ));
                }
                deny.push(d.clone());
            } else if support.deny && !on_the_way(d) {
                deny.push(d.clone());
            }
        }

        if support.deny {
            // The folders whose other children are hidden: the home folder, and every folder
            // between a grant and its drive root that isn't readable itself.
            let home = home.filter(|h| !within(h));
            let mut parents: BTreeSet<PathBuf> = BTreeSet::new();
            if let Some(home) = home {
                parents.insert(home.to_path_buf());
            }
            for g in &grants {
                for a in g.ancestors().skip(1) {
                    if a.parent().is_none() {
                        break;
                    }
                    if !within(a) {
                        parents.insert(a.to_path_buf());
                    }
                }
            }
            // What the cap must not reach first: the home folder's children, then the data
            // root's (other chats' workspaces); then the rest, shallow first, so a granted
            // folder beside thousands of others can't crowd them out.
            let rank = |p: &Path| {
                let tier = if Some(p) == home {
                    0
                } else if denied.iter().any(|d| p.starts_with(d)) {
                    1
                } else {
                    2
                };
                (tier, p.components().count())
            };
            let mut parents: Vec<PathBuf> = parents.into_iter().collect();
            parents.sort_by_key(|p| rank(p));
            // Listed lazily and opened one by one, so a command never reads more than the
            // cap's worth of folders, however many chats there are.
            'hide: for parent in parents {
                if deny.len() >= MAX_HIDDEN {
                    break;
                }
                for child in disk.subfolders(&parent) {
                    if on_the_way(&child)
                        || within(&child)
                        || deny.contains(&child)
                        || !disk.can_deny(&child)
                    {
                        continue;
                    }
                    deny.push(child);
                    if deny.len() >= MAX_HIDDEN {
                        tracing::debug!(max = MAX_HIDDEN, "command sandbox: hidden-folder cap");
                        break 'hide;
                    }
                }
            }
        }

        let mut enumerate: Vec<PathBuf> = Vec::new();
        if support.enumerate {
            for g in &grants {
                if let Some(root) = g.ancestors().last() {
                    if !enumerate.iter().any(|r| r == root) {
                        enumerate.push(root.to_path_buf());
                    }
                }
            }
        }
        Ok(Self {
            read_write,
            read,
            deny,
            enumerate,
        })
    }
}

/// What planning reads from the disk.
trait Disk {
    fn is_dir(&self, path: &Path) -> bool;
    /// The folders directly in `path`, as the listing is read: real folders, cloud-sync
    /// folders such as OneDrive (reparse points that aren't links) included, but never links
    /// (symbolic links, junctions), whose targets are hidden or granted where they are.
    fn subfolders<'a>(&'a self, path: &Path) -> Box<dyn Iterator<Item = PathBuf> + 'a>;
    /// Whether a request can deny `path`: this process can open it, or denying it fails the
    /// container's start.
    fn can_deny(&self, path: &Path) -> bool;
}

struct RealDisk;

impl Disk for RealDisk {
    fn is_dir(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.is_dir())
    }

    fn subfolders<'a>(&'a self, path: &Path) -> Box<dyn Iterator<Item = PathBuf> + 'a> {
        let Ok(entries) = std::fs::read_dir(path) else {
            return Box::new(std::iter::empty());
        };
        // On Windows an entry's type comes with the listing, reparse tag included: `is_dir`
        // is false for links (name-surrogate tags) and true for OneDrive's cloud folders.
        Box::new(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path()),
        )
    }

    fn can_deny(&self, path: &Path) -> bool {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Needed to open a folder.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        // Opening (not listing) it: listing a cloud folder can make it download its contents.
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .is_ok()
    }
}

/// A command running in its container, the container's folder, its relay if it has a proxy,
/// and the protection of the repositories it could write. Dropping it kills the tree and
/// tears the container down, then removes the folder, stops the relay and lets the git
/// folders go (fields drop in order).
struct Contained {
    process: v1::MxcProcess,
    /// Held, not used: the container's folder is removed when dropped.
    _folders: Option<ContainerFolders>,
    /// Held until the command has ended: stops when dropped.
    relay: Option<Relay>,
    guard: Guard,
}

impl Started for Contained {
    fn take_output(&mut self) -> Vec<Output> {
        [self.process.take_stdout(), self.process.take_stderr()]
            .into_iter()
            .flatten()
            .collect()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        self.process.try_wait()
    }

    fn kill(&mut self) {
        // Terminates the container's job object and waits for it to empty; fails harmlessly
        // when nothing is left.
        let _ = self.process.kill();
    }

    /// The tree is gone: moves aside what it created in place of a protected git entry.
    fn finish(&mut self) -> Vec<String> {
        let checking = Instant::now();
        let notes = self.guard.finish();
        tracing::debug!(
            ms = checking.elapsed().as_millis(),
            "command sandbox: git folders checked"
        );
        notes
    }
}

/// `program` and `args` as one Windows command line, quoted so that the C runtime's (and
/// `CommandLineToArgvW`'s) splitting gives them back.
fn command_line(program: &Path, args: &[OsString]) -> Result<String, String> {
    let program = string(program.as_os_str())?;
    // Unreachable for a real path: Windows file names can't contain quotes.
    if program.contains('"') {
        return Err("the program's path contains a quote".into());
    }
    let mut line = format!("\"{program}\"");
    for arg in args {
        line.push(' ');
        quote(&string(arg)?, &mut line);
    }
    Ok(line)
}

/// Appends `arg` to `line` as one argument: as is when nothing needs quoting, otherwise in
/// quotes with each quote and the backslashes before it (and those at the end) escaped.
fn quote(arg: &str, line: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        line.push_str(arg);
        return;
    }
    line.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        if c == '\\' {
            backslashes += 1;
            continue;
        }
        let escaped = if c == '"' {
            backslashes * 2 + 1
        } else {
            backslashes
        };
        line.extend(std::iter::repeat_n('\\', escaped));
        line.push(c);
        backslashes = 0;
    }
    line.extend(std::iter::repeat_n('\\', backslashes * 2));
    line.push('"');
}

fn string(s: &OsStr) -> Result<String, String> {
    s.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("`{}` isn't valid Unicode", s.to_string_lossy()))
}

fn strings(paths: &[PathBuf]) -> Result<Vec<String>, String> {
    paths.iter().map(|p| string(p.as_os_str())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};

    const BOTH: Support = Support {
        deny: true,
        enumerate: true,
        guard: true,
        nested: true,
    };

    /// An in-memory folder tree, counting the folders planning reads.
    struct FakeDisk {
        tree: HashMap<PathBuf, Vec<PathBuf>>,
        listed: std::cell::Cell<usize>,
        opened: std::cell::Cell<usize>,
    }

    impl FakeDisk {
        /// `dirs` are full paths; every ancestor exists too.
        fn new(dirs: &[&str]) -> Self {
            let mut tree: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
            for d in dirs {
                let mut child = PathBuf::from(d);
                tree.entry(child.clone()).or_default();
                while let Some(parent) = child.parent() {
                    let kids = tree.entry(parent.to_path_buf()).or_default();
                    if !kids.contains(&child) {
                        kids.push(child.clone());
                    }
                    child = parent.to_path_buf();
                }
            }
            for kids in tree.values_mut() {
                kids.sort();
            }
            Self {
                tree,
                listed: Default::default(),
                opened: Default::default(),
            }
        }
    }

    impl Disk for FakeDisk {
        fn is_dir(&self, path: &Path) -> bool {
            self.tree.contains_key(path)
        }
        fn subfolders<'a>(&'a self, path: &Path) -> Box<dyn Iterator<Item = PathBuf> + 'a> {
            let kids = self.tree.get(path).map_or(&[][..], Vec::as_slice);
            Box::new(
                kids.iter()
                    .inspect(|_| self.listed.set(self.listed.get() + 1))
                    .cloned(),
            )
        }
        fn can_deny(&self, _: &Path) -> bool {
            self.opened.set(self.opened.get() + 1);
            true
        }
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    /// A user's machine: the data root in the home folder with three chats' workspaces, a
    /// project on another drive, and the system's program folders.
    fn machine() -> FakeDisk {
        FakeDisk::new(&[
            r"C:\Users\u\.ssh",
            r"C:\Users\u\Documents\taxes",
            r"C:\Users\u\AppData\Local",
            r"C:\Users\u\.og\logs",
            r"C:\Users\u\.og\workspaces\a\.home",
            r"C:\Users\u\.og\workspaces\b",
            r"C:\Users\u\.og\workspaces\c",
            r"C:\Users\Public",
            r"C:\Program Files\Git",
            r"C:\ProgramData",
            r"C:\Windows\System32",
            r"C:\dev\other",
            r"D:\work\proj\src",
            r"D:\work\secret",
            r"D:\games",
        ])
    }

    fn run_policy() -> SandboxPolicy {
        SandboxPolicy::for_run(
            Path::new(r"\\?\C:\Users\u\.og\workspaces\a"),
            [(PathBuf::from(r"\\?\D:\work\proj"), false)],
            vec![PathBuf::from(r"\\?\C:\Users\u\.og")],
        )
    }

    fn system() -> Vec<PathBuf> {
        paths(&[
            r"C:\Program Files",
            r"C:\Program Files (x86)",
            r"C:\ProgramData",
        ])
    }

    #[test]
    fn grants_the_workspace_folders_and_system_and_hides_whats_beside_them() {
        let plan = Paths::plan(
            &run_policy(),
            &system(),
            Some(Path::new(r"C:\Users\u")),
            BOTH,
            &machine(),
        )
        .unwrap();
        assert_eq!(plan.read_write, paths(&[r"C:\Users\u\.og\workspaces\a"]));
        // Verbatim prefixes are gone, and a system folder that doesn't exist is left out.
        assert_eq!(
            plan.read,
            paths(&[r"D:\work\proj", r"C:\Program Files", r"C:\ProgramData"])
        );
        // The data root itself isn't denied (the workspace is looked up through it); what's
        // beside the way to the workspace and the project is: the home folder's children,
        // the data root's, then the rest shallowest first.
        assert_eq!(
            plan.deny,
            paths(&[
                r"C:\Users\u\.ssh",
                r"C:\Users\u\AppData",
                r"C:\Users\u\Documents",
                r"C:\Users\u\.og\logs",
                r"C:\Users\u\.og\workspaces\b",
                r"C:\Users\u\.og\workspaces\c",
                r"C:\Users\Public",
                r"D:\work\secret",
            ])
        );
        // Drive roots are never denied, and nothing on the way to a grant is.
        for kept in [r"C:\dev", r"C:\Windows", r"D:\games", r"C:\Users\u\.og"] {
            assert!(!plan.deny.contains(&PathBuf::from(kept)), "{kept}");
        }
        assert_eq!(plan.enumerate, paths(&[r"C:\", r"D:\"]));
    }

    #[test]
    fn a_denied_path_without_a_grant_inside_is_denied_itself() {
        let policy = SandboxPolicy::for_run(
            Path::new(r"C:\Users\u\.og\workspaces\a"),
            [],
            paths(&[r"C:\dev", r"C:\missing"]),
        );
        let plan = Paths::plan(&policy, &[], None, BOTH, &machine()).unwrap();
        assert_eq!(plan.deny[0], PathBuf::from(r"C:\dev"));
        assert!(!plan.deny.contains(&PathBuf::from(r"C:\missing")));
    }

    #[test]
    fn without_os_support_nothing_is_denied_or_enumerated() {
        let none = Support {
            deny: false,
            enumerate: false,
            guard: false,
            nested: false,
        };
        let plan = Paths::plan(
            &run_policy(),
            &system(),
            Some(Path::new(r"C:\Users\u")),
            none,
            &machine(),
        )
        .unwrap();
        assert_eq!(plan.read_write.len(), 1);
        assert!(
            plan.deny.is_empty() && plan.enumerate.is_empty(),
            "{plan:?}"
        );

        // A denied folder inside a granted one can't be left to the default: refused.
        let policy = SandboxPolicy::for_run(
            Path::new(r"C:\Users\u\.og\workspaces\a"),
            [],
            paths(&[r"C:\Users\u\.og\workspaces\a\.home"]),
        );
        let e = Paths::plan(&policy, &[], None, none, &machine()).unwrap_err();
        assert!(e.contains("can't keep"), "{e}");
        let plan = Paths::plan(&policy, &[], None, BOTH, &machine()).unwrap();
        assert_eq!(
            plan.deny[0],
            PathBuf::from(r"C:\Users\u\.og\workspaces\a\.home")
        );
    }

    #[test]
    fn hidden_folders_are_capped_home_folder_first() {
        let mut dirs: Vec<String> = (0..MAX_HIDDEN + 50)
            .map(|i| format!(r"C:\Users\u\.og\workspaces\w{i:04}"))
            .collect();
        dirs.push(r"C:\Users\u\.og\workspaces\a".into());
        dirs.push(r"C:\Users\u\Documents".into());
        let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        let disk = FakeDisk::new(&dirs);
        let plan = Paths::plan(
            &run_policy(),
            &[],
            Some(Path::new(r"C:\Users\u")),
            BOTH,
            &disk,
        )
        .unwrap();
        assert_eq!(plan.deny.len(), MAX_HIDDEN);
        assert_eq!(plan.deny[0], PathBuf::from(r"C:\Users\u\Documents"));
        // Listing stops at the cap: the workspaces past it are never read or opened.
        assert!(disk.listed.get() <= MAX_HIDDEN + 3, "{}", disk.listed.get());
        assert_eq!(disk.opened.get(), MAX_HIDDEN);
    }

    #[test]
    fn a_crowded_granted_folder_cant_crowd_out_the_home_folder_or_data_root() {
        // A project beside 600 others, as shallow as the home folder's children.
        let mut dirs: Vec<String> = (0..600).map(|i| format!(r"D:\repos\p{i:03}")).collect();
        dirs.extend(
            [
                r"C:\Users\u\.ssh",
                r"C:\Users\u\Documents",
                r"C:\Users\u\OneDrive\Desktop",
                r"C:\Users\u\.og\workspaces\a",
                r"C:\Users\u\.og\workspaces\b",
            ]
            .map(String::from),
        );
        let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        let policy = SandboxPolicy::for_run(
            Path::new(r"C:\Users\u\.og\workspaces\a"),
            [(PathBuf::from(r"D:\repos\p000"), false)],
            vec![PathBuf::from(r"C:\Users\u\.og")],
        );
        let plan = Paths::plan(
            &policy,
            &[],
            Some(Path::new(r"C:\Users\u")),
            BOTH,
            &FakeDisk::new(&dirs),
        )
        .unwrap();
        assert_eq!(plan.deny.len(), MAX_HIDDEN);
        assert_eq!(
            plan.deny[..4],
            paths(&[
                r"C:\Users\u\.ssh",
                r"C:\Users\u\Documents",
                r"C:\Users\u\OneDrive",
                r"C:\Users\u\.og\workspaces\b",
            ])
        );
    }

    /// What a Python installed only for the user adds: read access to it, and no name in
    /// `AppData`, however many folders compete for the cap.
    #[test]
    fn a_nested_folder_leaves_everything_beside_it_hidden() {
        let python = r"C:\Users\u\AppData\Local\Programs\Python\Python312";
        let nested = Nested {
            read: vec![PathBuf::from(format!(r"\\?\{python}"))],
            deny: vec![PathBuf::from(format!(r"\\?\{python}\pip.ini"))],
        };
        let home = Path::new(r"C:\Users\u");
        for crowd in [0, 600] {
            let mut dirs: Vec<String> = (0..crowd)
                .flat_map(|i| {
                    [
                        format!(r"C:\Users\u\.og\workspaces\w{i:03}"),
                        format!(r"D:\work\p{i:03}"),
                    ]
                })
                .collect();
            dirs.extend(
                [
                    r"C:\Users\u\.ssh",
                    r"C:\Users\u\.og\workspaces\a",
                    r"C:\Users\u\AppData\Local\Programs\Other",
                    r"C:\Users\u\AppData\Roaming\Recent",
                    r"D:\work\proj",
                    python,
                ]
                .map(String::from),
            );
            let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
            let disk = FakeDisk::new(&dirs);
            let plain_plan = Paths::plan(&run_policy(), &[], Some(home), BOTH, &disk).unwrap();
            assert!(plain_plan.deny.contains(&home.join("AppData")));
            let mut plan = Paths::plan(&run_policy(), &[], Some(home), BOTH, &disk).unwrap();
            plan.nest(&nested);
            assert_eq!(plan.read.last(), Some(&PathBuf::from(python)));
            // As without it, and the file.
            let (file, denied) = plan.deny.split_last().unwrap();
            assert_eq!(file, &Path::new(python).join("pip.ini"));
            assert_eq!(denied, plain_plan.deny);
            assert_eq!(plan.enumerate, plain_plan.enumerate);
        }
    }

    #[test]
    fn a_nested_folder_isnt_hidden_by_a_grant_beside_or_inside_it() {
        let python = Path::new(r"C:\Users\u\AppData\Local\Programs\Python\Python312");
        let disk = FakeDisk::new(&[
            r"C:\Users\u\.og\workspaces\a",
            r"C:\Users\u\AppData\Local\Programs\Python\Python39",
            r"C:\Users\u\AppData\Local\Programs\Python\Python312\Lib",
            r"C:\Users\u\AppData\Local\Programs\Python\Python312\Scripts",
        ]);
        for grant in [python.with_file_name("Python39"), python.join("Scripts")] {
            let policy = SandboxPolicy::for_run(
                Path::new(r"C:\Users\u\.og\workspaces\a"),
                [(grant, true)],
                vec![PathBuf::from(r"C:\Users\u\.og")],
            );
            let mut plan =
                Paths::plan(&policy, &[], Some(Path::new(r"C:\Users\u")), BOTH, &disk).unwrap();
            assert!(plan.deny.iter().any(|d| d.starts_with(python)), "{plan:?}");
            plan.nest(&Nested {
                read: vec![python.to_path_buf()],
                deny: vec![],
            });
            assert!(!plan.deny.iter().any(|d| d.starts_with(python)), "{plan:?}");
            assert!(plan.read.contains(&python.to_path_buf()));
        }
    }

    #[test]
    fn a_denied_path_that_doesnt_exist_is_left_out_even_inside_a_grant() {
        let policy = SandboxPolicy::for_run(
            Path::new(r"C:\Users\u\.og\workspaces\a"),
            [],
            paths(&[r"C:\Users\u\.og\workspaces\a\missing"]),
        );
        let none = Support {
            deny: false,
            enumerate: false,
            guard: false,
            nested: false,
        };
        for support in [none, BOTH] {
            let plan = Paths::plan(&policy, &[], None, support, &machine()).unwrap();
            assert!(
                plan.deny.iter().all(|d| !d.ends_with("missing")),
                "{plan:?}"
            );
        }
    }

    #[test]
    fn a_granted_home_folder_hides_nothing_in_it() {
        let policy = SandboxPolicy::for_run(
            Path::new(r"C:\Users\u\.og\workspaces\a"),
            [(PathBuf::from(r"C:\Users\u"), false)],
            vec![],
        );
        let plan = Paths::plan(
            &policy,
            &[],
            Some(Path::new(r"C:\Users\u")),
            BOTH,
            &machine(),
        )
        .unwrap();
        assert_eq!(plan.deny, paths(&[r"C:\Users\Public"]));
    }

    #[test]
    fn command_lines_split_back_into_the_same_arguments() {
        let line = |args: &[&str]| {
            command_line(
                Path::new(r"C:\Windows\System32\cmd.exe"),
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
            )
            .unwrap()
        };
        assert_eq!(
            line(&["-NoProfile", "-Command", "AAB+/=="]),
            r#""C:\Windows\System32\cmd.exe" -NoProfile -Command AAB+/=="#
        );
        // `run_command`'s PowerShell bootstrap (spaces, parentheses, single quotes, base64)
        // is quoted whole, with nothing inside escaped.
        let bootstrap = super::super::exec::ps_bootstrap("Write-Error \"x\" 'y' C:\\z\\");
        assert_eq!(
            line(&["-Command", &bootstrap]),
            format!(r#""C:\Windows\System32\cmd.exe" -Command "{bootstrap}""#)
        );
        assert_eq!(
            line(&["a b", ""]),
            r#""C:\Windows\System32\cmd.exe" "a b" """#
        );
        // Backslashes are literal unless they precede a quote (or the closing one).
        assert_eq!(
            line(&[r"C:\a\", r#"say "hi""#, r#"a\"b"#, r"C:\x y\"]),
            r#""C:\Windows\System32\cmd.exe" C:\a\ "say \"hi\"" "a\\\"b" "C:\x y\\""#
        );
    }

    const GUID: &str = "35713a83-dc67-4109-9c5e-c02dea4f2412";

    fn container_name(guid: &str) -> String {
        format!("sandbox.{{{guid}}}")
    }

    /// A fresh, canonical (plain) temporary folder.
    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opengent-mxc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        plain(&std::fs::canonicalize(dir).unwrap())
    }

    /// Makes `link` a junction to `target`.
    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn container_folders_are_known_by_their_exact_name() {
        for name in [container_name(GUID), container_name(&GUID.to_uppercase())] {
            assert!(is_container_folder(OsStr::new(&name)), "{name}");
        }
        for name in [
            "sandbox.{x}",
            "sandbox.35713a83-dc67-4109-9c5e-c02dea4f2412",
            "sandbox.{35713a83-dc67-4109-9c5e-c02dea4f2412}x",
            "sandbox.{35713a83+dc67-4109-9c5e-c02dea4f2412}",
            "sandbox.{35713a83-dc67-4109-9c5e-c02dea4f241}",
            "Sandbox.{35713a83-dc67-4109-9c5e-c02dea4f2412}",
            "opengent.commandrelay.1.2",
        ] {
            assert!(!is_container_folder(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn only_the_new_container_folder_is_removed() {
        let packages = scratch().join("Packages");
        let earlier = packages.join(container_name(GUID));
        std::fs::create_dir_all(&earlier).unwrap();
        std::fs::create_dir(packages.join("other")).unwrap();
        let folders = ContainerFolders::before(packages.clone());
        let made = packages.join(container_name("00000000-0000-0000-0000-00000000000a"));
        std::fs::create_dir_all(made.join(r"AC\Temp")).unwrap();
        std::fs::write(made.join(r"AC\Temp\t.txt"), "x").unwrap();
        drop(folders);
        assert!(!made.exists());
        // Packages was there before: it stays, with everything else in it.
        assert!(earlier.is_dir() && packages.join("other").is_dir());
        let _ = std::fs::remove_dir_all(packages.parent().unwrap());
    }

    #[test]
    fn none_is_removed_when_more_than_one_is_new() {
        let packages = scratch().join("Packages");
        let folders = ContainerFolders::before(packages.clone());
        let names = [GUID, "00000000-0000-0000-0000-00000000000a"].map(container_name);
        for name in &names {
            std::fs::create_dir_all(packages.join(name)).unwrap();
        }
        drop(folders);
        for name in &names {
            assert!(packages.join(name).is_dir(), "{name}");
        }
        let _ = std::fs::remove_dir_all(packages.parent().unwrap());
    }

    #[test]
    fn none_is_removed_when_a_listing_was_incomplete() {
        let base = scratch();
        // `Packages` a file: listing it fails, and isn't taken as empty.
        let packages = base.join("Packages");
        std::fs::write(&packages, "x").unwrap();
        assert!(ContainerFolders::before(packages.clone()).names.is_none());

        let packages = base.join("Packages2");
        let made = packages.join(container_name(GUID));
        std::fs::create_dir_all(&made).unwrap();
        drop(ContainerFolders {
            packages: packages.clone(),
            existed: true,
            names: None,
        });
        assert!(made.is_dir());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn packages_goes_too_if_it_came_with_the_folder_and_is_empty() {
        let base = scratch();
        let packages = base.join("Packages");
        let folders = ContainerFolders::before(packages.clone());
        std::fs::create_dir_all(packages.join(container_name(GUID))).unwrap();
        drop(folders);
        assert!(!packages.exists());

        // Not when something else is in it.
        let folders = ContainerFolders::before(packages.clone());
        std::fs::create_dir_all(packages.join(container_name(GUID))).unwrap();
        std::fs::write(packages.join("kept.txt"), "x").unwrap();
        drop(folders);
        assert!(packages.join("kept.txt").is_file());
        assert!(!packages.join(container_name(GUID)).exists());
        let _ = std::fs::remove_dir_all(base);
    }

    /// A moment every file a test made is older than.
    fn later() -> SystemTime {
        SystemTime::now() + Duration::from_secs(60)
    }

    #[test]
    fn a_home_sweep_removes_only_what_a_containers_start_leaves() {
        let guid = |n: u32| container_name(&format!("{n:08}-0000-0000-0000-000000000000"));
        let home = scratch().join("home");
        let packages = home.join(r"AppData\Local\Packages");
        let make = |name: &str, files: &[&str]| {
            std::fs::create_dir_all(packages.join(name).join(r"AC\Temp")).unwrap();
            for file in files {
                std::fs::write(packages.join(name).join(file), "x").unwrap();
            }
        };
        make(&guid(1), &[]);
        make(
            &guid(2),
            &[r"AC\Temp\__PSScriptPolicyTest_oe1vyyzk.tc2.ps1"],
        );
        // Killed before all of it was made.
        std::fs::create_dir_all(packages.join(guid(3))).unwrap();

        // Nothing is older than this.
        sweep_container_folders(&home, SystemTime::UNIX_EPOCH);
        assert_eq!(container_folders(&packages).unwrap().len(), 3);
        sweep_container_folders(&home, later());
        assert!(!packages.exists());
        assert!(home.join(r"AppData\Local").is_dir());

        // Anything else in one, or another name: left whole.
        make(
            &guid(4),
            &[
                r"AC\Temp\__PSScriptPolicyTest_oe1vyyzk.tc2.ps1",
                r"AC\Temp\notes.txt",
            ],
        );
        make(&guid(5), &["data.txt"]);
        make("Contoso.App", &[]);
        make(&guid(6), &[]);
        make(&guid(7), &[r"AC\Temp\__PSScriptPolicyTest_notes.txt"]);
        sweep_container_folders(&home, later());
        let left: Vec<_> = container_folders(&packages).unwrap().into_iter().collect();
        assert_eq!(left, [4, 5, 7].map(|n| OsString::from(guid(n))));
        for kept in [
            guid(4) + r"\AC\Temp\__PSScriptPolicyTest_oe1vyyzk.tc2.ps1",
            guid(4) + r"\AC\Temp\notes.txt",
            guid(5) + r"\data.txt",
            r"Contoso.App\AC\Temp".to_owned(),
        ] {
            assert!(packages.join(&kept).exists(), "{kept}");
        }
        // A home without any, or that isn't there.
        sweep_container_folders(&home.join("none"), later());
        let _ = std::fs::remove_dir_all(home.parent().unwrap());
    }

    #[test]
    fn only_powershells_own_test_files_are_recognised() {
        for (name, is) in [
            ("__PSScriptPolicyTest_oe1vyyzk.tc2.ps1", true),
            ("__PSScriptPolicyTest_oe1vyyzk.tc2.psm1", true),
            ("__PSScriptPolicyTest_notes.txt", false),
            ("__PSScriptPolicyTest_results.ps1", false),
            ("__PSScriptPolicyTest_oe1vyyzk.tc2.ps1.bak", false),
            ("__PSScriptPolicyTest_oe1vyyzk.tc2.old.ps1", false),
            ("my__PSScriptPolicyTest_oe1vyyzk.tc2.ps1", false),
        ] {
            assert_eq!(is_policy_test_file(OsStr::new(name)), is, "{name}");
        }
    }

    #[test]
    fn a_home_sweep_follows_no_link() {
        let base = scratch();
        let elsewhere = base.join("elsewhere");
        let target = elsewhere.join(container_name(GUID));
        std::fs::create_dir_all(target.join(r"AC\Temp")).unwrap();
        // `Packages`, a container's folder, and `AC` in one.
        let packages = |home: &str| base.join(home).join(r"AppData\Local\Packages");
        std::fs::create_dir_all(packages("a").parent().unwrap()).unwrap();
        junction(&packages("a"), &elsewhere);
        std::fs::create_dir_all(packages("b")).unwrap();
        junction(&packages("b").join(container_name(GUID)), &target);
        let own = packages("c").join(container_name(GUID));
        std::fs::create_dir_all(&own).unwrap();
        junction(&own.join("AC"), &target.join("AC"));
        for home in ["a", "b", "c"] {
            sweep_container_folders(&base.join(home), later());
            assert!(target.join(r"AC\Temp").is_dir(), "{home}");
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_check_sweep_removes_only_old_check_folders() {
        let base = scratch();
        let names: Vec<String> = [CHECK, GUARD_CHECK, NETWORK_CHECK]
            .iter()
            .map(|prefix| {
                let path = check_folder(prefix);
                path.file_name().unwrap().to_str().unwrap().to_owned()
            })
            .collect();
        for name in &names {
            std::fs::create_dir_all(base.join(name).join("ws")).unwrap();
            std::fs::write(base.join(name).join("secret.txt"), "x").unwrap();
        }
        let others = [
            format!("{CHECK}notes"),
            format!("my-{CHECK}{GUID}"),
            format!("{CHECK}{GUID}.bak"),
        ];
        for name in &others {
            std::fs::create_dir_all(base.join(name)).unwrap();
        }
        let target = base.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), "x").unwrap();
        let link = base.join(format!("{CHECK}{}", uuid::Uuid::new_v4()));
        junction(&link, &target);

        sweep_check_folders(&base, SystemTime::UNIX_EPOCH);
        assert!(names.iter().all(|n| base.join(n).is_dir()));
        sweep_check_folders(&base, later());
        assert!(!names.iter().any(|n| base.join(n).exists()));
        assert!(others.iter().all(|n| base.join(n).is_dir()));
        assert!(link.exists() && target.join("keep.txt").is_file());
        let _ = std::fs::remove_dir_all(base);
    }

    /// The command could have made any folder on the way a link elsewhere.
    #[test]
    fn nothing_is_removed_through_a_link() {
        let base = scratch();
        let elsewhere = base.join("elsewhere");
        let target = elsewhere.join(container_name(GUID));
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("keep.txt"), "x").unwrap();

        // `Packages` itself a link.
        let packages = base.join(r"home\Packages");
        std::fs::create_dir_all(packages.parent().unwrap()).unwrap();
        let folders = ContainerFolders::before(packages.clone());
        junction(&packages, &elsewhere);
        drop(folders);
        assert!(target.join("keep.txt").is_file());
        assert!(packages.exists(), "the link was removed");

        // The container's folder a link.
        let packages = base.join(r"home2\Packages");
        std::fs::create_dir_all(&packages).unwrap();
        let folders = ContainerFolders::before(packages.clone());
        let link = packages.join(container_name(GUID));
        junction(&link, &target);
        drop(folders);
        assert!(target.join("keep.txt").is_file());
        assert!(link.exists(), "the link was removed");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn requests_deny_network_clipboard_and_input_and_pass_the_environment() {
        let launch = Launch {
            program: r"C:\Windows\System32\cmd.exe".into(),
            args: vec!["/c".into(), "ver".into()],
            cwd: r"\\?\C:\Users\u\.og\workspaces\a".into(),
            env: BTreeMap::from([("SystemRoot".into(), r"C:\Windows".into())]),
        };
        let plan = Paths {
            read_write: paths(&[r"C:\ws"]),
            read: paths(&[r"C:\ro"]),
            deny: paths(&[r"C:\no"]),
            enumerate: paths(&[r"C:\"]),
        };
        let r = request(&launch, &plan, None).unwrap();
        assert_eq!(r.command, r#""C:\Windows\System32\cmd.exe" /c ver"#);
        assert_eq!(
            r.working_directory.as_deref(),
            Some(r"C:\Users\u\.og\workspaces\a")
        );
        assert_eq!(
            r.environment,
            Some(vec![("SystemRoot".into(), r"C:\Windows".into())])
        );
        assert_eq!(r.inherit_default_environment, Some(false));
        let fs = r.filesystem.unwrap();
        assert_eq!(
            (fs.readwrite_paths, fs.readonly_paths, fs.denied_paths),
            (
                vec![r"C:\ws".into()],
                vec![r"C:\ro".into()],
                vec![r"C:\no".into()]
            )
        );
        let v1::Containment::ProcessContainer(config) = r.containment else {
            panic!("not a ProcessContainer");
        };
        assert_eq!(
            config.filesystem.unwrap().enumerate_paths,
            vec![r"C:\".to_owned()]
        );
        let network = r.network.unwrap();
        assert_eq!(
            network.egress.unwrap().default,
            Some(v1::NetworkAction::Deny)
        );
        let ingress = network.ingress.unwrap();
        assert_eq!(ingress.default, Some(v1::NetworkAction::Deny));
        assert_eq!(ingress.host_loopback, Some(v1::NetworkAction::Deny));
        assert!(network.runtime_config.is_none());
        let ui = r.ui.unwrap();
        assert_eq!(ui.clipboard, v1::ClipboardPolicy::None);
        assert!(!ui.allow_input_injection);
    }

    #[test]
    fn a_proxied_request_may_reach_only_its_relay() {
        let launch = Launch {
            program: r"C:\Windows\System32\cmd.exe".into(),
            args: vec![],
            cwd: r"C:\ws".into(),
            env: BTreeMap::new(),
        };
        let peer = Peer {
            port: 4567,
            profile: "opengent.commandrelay.1.abc".into(),
        };
        let r = request(&launch, &Paths::default(), Some(&peer)).unwrap();
        let network = r.network.unwrap();
        // No direct egress at all: the peer is the only way out.
        let egress = network.egress.unwrap();
        assert_eq!(egress.default, Some(v1::NetworkAction::Deny));
        assert!(egress.allow.is_none() && egress.deny.is_none());
        // Not the host's loopback (which would open every loopback port).
        let ingress = network.ingress.unwrap();
        assert_eq!(ingress.default, Some(v1::NetworkAction::Allow));
        assert_eq!(ingress.host_loopback, Some(v1::NetworkAction::Deny));
        assert_eq!(
            network.runtime_config.unwrap().network_proxy.as_deref(),
            Some("http://127.0.0.1:4567")
        );
        let v1::Containment::ProcessContainer(config) = r.containment else {
            panic!("not a ProcessContainer");
        };
        assert_eq!(
            config.network.unwrap().allowed_proxy_peer.as_deref(),
            Some("opengent.commandrelay.1.abc")
        );
        // Without a relay (network off), no peer and nothing open.
        let r = request(&launch, &Paths::default(), None).unwrap();
        let network = r.network.unwrap();
        assert_eq!(
            network.ingress.unwrap().host_loopback,
            Some(v1::NetworkAction::Deny)
        );
        assert!(network.runtime_config.is_none());
        let v1::Containment::ProcessContainer(config) = r.containment else {
            panic!("not a ProcessContainer");
        };
        assert!(config.network.is_none());
    }

    #[test]
    fn proxy_variables_are_pointed_at_the_relay() {
        let mut env: BTreeMap<OsString, OsString> = BTreeMap::from([
            ("HTTP_PROXY".into(), "http://127.0.0.1:4000".into()),
            ("HTTPS_PROXY".into(), "http://127.0.0.1:4000".into()),
            ("NODE_USE_ENV_PROXY".into(), "1".into()),
            ("OTHER".into(), "http://127.0.0.1:40000".into()),
        ]);
        point_proxy_at(&mut env, 4000, 5000);
        let get = |k: &str| env[OsStr::new(k)].to_string_lossy().into_owned();
        assert_eq!(get("HTTP_PROXY"), "http://127.0.0.1:5000");
        assert_eq!(get("HTTPS_PROXY"), "http://127.0.0.1:5000");
        assert_eq!(get("NODE_USE_ENV_PROXY"), "1");
        assert_eq!(get("OTHER"), "http://127.0.0.1:40000");
    }

    /// Stands in for the proxy in the network test command: sends one connection's first line
    /// back. Its port, and its thread.
    fn echo_proxy() -> (u16, std::thread::JoinHandle<()>) {
        use std::io::{BufRead as _, BufReader, Write as _};

        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = proxy.local_addr().unwrap().port();
        let echo = std::thread::spawn(move || {
            let (mut stream, _) = proxy.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            stream.write_all(line.as_bytes()).unwrap();
        });
        (port, echo)
    }

    /// The network test command outside the sandbox, with a listener on this computer as the
    /// local network's device: open, it's reported; without a target, that part is gone.
    #[test]
    fn the_network_test_reports_a_reachable_local_network() {
        use std::net::{Ipv4Addr, TcpListener};

        let (proxy_port, echo) = echo_proxy();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let device = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr().unwrap().port());
        // Nothing listens on port 1, the other loopback service's here.
        let script = network_test_script(1, 1, Some(device), "token");
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .env("HTTP_PROXY", format!("http://127.0.0.1:{proxy_port}"))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(33), "{out:?}");
        echo.join().unwrap();

        let without = network_test_script(1, 2, None, "token");
        assert!(
            !without.contains("exit 33") && !without.contains("{LAN}"),
            "{without}"
        );
    }

    #[test]
    fn network_access_is_refused_rather_than_granted() {
        let launch = Launch {
            program: r"C:\Windows\System32\cmd.exe".into(),
            args: vec![],
            cwd: r"C:\".into(),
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
        let e = start(launch, &policy, &Nested::default(), BOTH)
            .err()
            .expect("refused");
        assert!(e.contains("network"), "{e}");
    }

    // Live tests: they need a host with a BaseContainer (Windows 11 24H2 or later). Run by
    // hand: `cargo test -p agent-core --lib sandbox::mxc -- --ignored`.

    use crate::sandbox::{Exit, Limits, Sandbox};
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    /// A data root with two chat workspaces, a read-only and a read-write granted folder,
    /// and a folder nothing grants, under a fresh temporary folder.
    struct Host {
        base: PathBuf,
        data: PathBuf,
        workspace: PathBuf,
        /// The user's home folder.
        home: PathBuf,
    }

    impl Host {
        fn new() -> Self {
            Self::under(&std::env::temp_dir())
        }

        /// In the user's home folder, where the app's data root is by default.
        fn in_home() -> Self {
            Self::under(&dirs::home_dir().unwrap())
        }

        fn under(parent: &Path) -> Self {
            let base = parent.join(format!(".opengent-mxc-{}", uuid::Uuid::new_v4()));
            for dir in [
                r"data\workspaces\chat\.home",
                r"data\workspaces\chat\.tmp",
                r"data\workspaces\other",
                "ro",
                "rw",
                "outside",
            ] {
                std::fs::create_dir_all(base.join(dir)).unwrap();
            }
            for (file, text) in [
                (r"data\settings.json", "app-settings"),
                (r"data\workspaces\other\notes.txt", "other-chat"),
                (r"ro\r.txt", "read-only-grant"),
                (r"outside\o.txt", "outside-grant"),
            ] {
                std::fs::write(base.join(file), text).unwrap();
            }
            let base = std::fs::canonicalize(&base).unwrap();
            Self {
                data: base.join("data"),
                workspace: base.join(r"data\workspaces\chat"),
                home: plain(&std::fs::canonicalize(dirs::home_dir().unwrap()).unwrap()),
                base,
            }
        }

        fn policy(&self) -> SandboxPolicy {
            SandboxPolicy::for_run(
                &self.workspace,
                [(self.base.join("ro"), false), (self.base.join("rw"), true)],
                vec![self.data.clone()],
            )
        }

        async fn run(&self, command: &str, timeout: Duration) -> (Exit, String) {
            let cancel = CancellationToken::new();
            self.run_with(command, timeout, &cancel).await.unwrap()
        }

        async fn run_with(
            &self,
            command: &str,
            timeout: Duration,
            cancel: &CancellationToken,
        ) -> Result<(Exit, String), String> {
            self.run_under(command, &self.policy(), timeout, cancel)
                .await
        }

        /// Runs `command` with `path` as the `PATH` it's started with.
        async fn run_on_path(&self, command: &str, path: OsString) -> (Exit, String) {
            let cancel = CancellationToken::new();
            self.run_in(command, &self.policy(), Some(path), MINUTE, &cancel)
                .await
                .unwrap()
        }

        /// Runs `command` under `policy`; its output, then the sandbox's notes.
        async fn run_under(
            &self,
            command: &str,
            policy: &SandboxPolicy,
            timeout: Duration,
            cancel: &CancellationToken,
        ) -> Result<(Exit, String), String> {
            self.run_in(command, policy, None, timeout, cancel).await
        }

        async fn run_in(
            &self,
            command: &str,
            policy: &SandboxPolicy,
            path: Option<OsString>,
            timeout: Duration,
            cancel: &CancellationToken,
        ) -> Result<(Exit, String), String> {
            let sandbox = Sandbox::with_backend(Arc::new(Mxc));
            assert_eq!(sandbox.probe(), Probe::Enforced);
            let launch = shell_launch(
                command,
                &ShellDirs {
                    cwd: self.workspace.clone(),
                    home: self.workspace.join(".home"),
                    tmp: self.workspace.join(".tmp"),
                },
                |name| match &path {
                    Some(path) if name == "PATH" => Some(path.clone()),
                    _ => std::env::var_os(name),
                },
            );
            let limits = Limits {
                timeout,
                max_output: 20_000,
                pause: None,
            };
            let ran = sandbox.run(launch, policy, false, limits, cancel).await?;
            assert!(ran.enforced);
            // Tearing the container down closes every end of its output pipes.
            assert!(!ran.outcome.incomplete, "{}", ran.outcome.output);
            let mut output = ran.outcome.output;
            for note in ran.outcome.notes {
                output.push_str(&format!("\n[{note}]"));
            }
            Ok((ran.outcome.exit, output))
        }

        fn path(&self, rel: &str) -> String {
            plain(&self.base.join(rel)).display().to_string()
        }

        /// Runs `command` with a proxy on `port`.
        async fn run_proxied(&self, command: &str, port: u16) -> (Exit, String) {
            self.run_proxied_for(command, port, MINUTE).await
        }

        async fn run_proxied_for(
            &self,
            command: &str,
            port: u16,
            timeout: Duration,
        ) -> (Exit, String) {
            let sandbox = Sandbox::with_backend(Arc::new(Mxc));
            assert!(sandbox.network_available());
            let launch = shell_launch(
                command,
                &ShellDirs {
                    cwd: self.workspace.clone(),
                    home: self.workspace.join(".home"),
                    tmp: self.workspace.join(".tmp"),
                },
                |name| std::env::var_os(name),
            );
            let mut policy = self.policy();
            policy.network = Network::Proxy {
                port,
                id: CommandId::new(),
            };
            let limits = Limits {
                timeout,
                max_output: 20_000,
                pause: None,
            };
            let ran = sandbox
                .run(launch, &policy, false, limits, &CancellationToken::new())
                .await
                .unwrap();
            assert!(ran.enforced);
            (ran.outcome.exit, ran.outcome.output)
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_probe_reports_enforced() {
        assert_eq!(Mxc.probe(), Probe::Enforced);
        // And git's configuration can be protected.
        assert!(host().unwrap().guard);
    }

    /// Not a test by itself: the app `live_a_killed_app_leaves_nothing_behind` kills, running
    /// a proxied command that doesn't end.
    #[tokio::test]
    #[ignore = "started by live_a_killed_app_leaves_nothing_behind"]
    async fn killed_app() {
        let Some(base_file) = std::env::var_os(KILLED_APP) else {
            return;
        };
        let h = Host::new();
        std::fs::write(base_file, h.base.to_str().unwrap()).unwrap();
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        h.run_proxied_for(
            "Set-Content started.tmp \"$PID $(([Uri]$env:HTTP_PROXY).Port)\"; \
             Rename-Item started.tmp started.txt; Start-Sleep 300",
            proxy.local_addr().unwrap().port(),
            5 * MINUTE,
        )
        .await;
    }

    const KILLED_APP: &str = "OPENGENT_TEST_KILLED_APP";

    /// What a killed app leaves (#146): its command and relay end and Windows removes the
    /// container's profile; the relay's profiles go when the next process starts a relay,
    /// and the container's folder in the workspace at the next start. The kill comes once the
    /// command runs, so this doesn't cover one while the relay is being created: there the
    /// guarantee is that Windows creates it in its job (`relay::spawn_in_container`).
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_a_killed_app_leaves_nothing_behind() {
        fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
            let started = Instant::now();
            while !done() {
                assert!(started.elapsed() < MINUTE, "{what}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        /// Killed however the test ends.
        struct App(std::process::Child);
        impl Drop for App {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let dir = scratch();
        let base_file = dir.join("base.txt");
        let app = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "sandbox::mxc::tests::killed_app"])
            .env(KILLED_APP, &base_file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut app = App(app);
        let id = app.0.id();
        let mut started = None;
        wait_until("the command didn't start", || {
            assert!(app.0.try_wait().unwrap().is_none(), "the app ended early");
            started = std::fs::read_to_string(&base_file).ok().and_then(|base| {
                let ws = Path::new(&base).join(r"data\workspaces\chat");
                let line = std::fs::read_to_string(ws.join("started.txt")).ok()?;
                Some((PathBuf::from(base), ws, line))
            });
            started.is_some()
        });
        let (base, ws, line) = started.unwrap();
        let (command, relay_port) = line.trim().split_once(' ').unwrap();
        let (command, relay_port): (u32, u16) =
            (command.parse().unwrap(), relay_port.parse().unwrap());
        let home = ws.join(".home");
        let in_home = home.join(r"AppData\Local\Packages");
        let packages = dirs::data_local_dir().unwrap().join("Packages");
        let relay_profiles = || {
            let prefix = format!("{}{id}.", relay::PREFIX);
            let entries = std::fs::read_dir(&packages).unwrap().flatten();
            entries
                .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
                .count()
        };
        assert!(relay::running(command));
        assert!(relay_profiles() > 0);
        // Only the command may connect to its relay; anyone sees that its port is taken.
        let relay_listens = || std::net::TcpListener::bind(("127.0.0.1", relay_port)).is_err();
        assert!(relay_listens());
        let containers = container_folders(&in_home).unwrap();
        assert_eq!(containers.len(), 1);

        app.0.kill().unwrap();
        app.0.wait().unwrap();
        wait_until("the command outlived the app", || !relay::running(command));
        wait_until("the relay outlived the app", || !relay_listens());
        for name in &containers {
            wait_until("the container's profile stayed", || {
                !packages.join(name).exists()
            });
        }
        wait_until("the relay's profiles stayed", || {
            relay::prune_stale_profiles();
            relay_profiles() == 0
        });

        // Nothing but the sweep removes this one (and hosts sweep only if this says so).
        assert!(Mxc.leaves_folders());
        assert_eq!(container_folders(&in_home).unwrap(), containers);
        Mxc.sweep_homes(&[home], SystemTime::now());
        assert!(!in_home.exists(), "{:?}", container_folders(&in_home));
        assert!(ws.join("started.txt").is_file());
        for dir in [base, dir] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A container's start points `TEMP`, `TMP` and `LOCALAPPDATA` at a folder of its own in
    /// the command's home (#217): the command (and what it starts) gets the workspace's
    /// folders back, and the container's folder is gone once it ends.
    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_commands_use_the_workspace_folders_and_leave_no_container_folder() {
        let h = Host::new();
        let packages = h.workspace.join(r".home\AppData\Local\Packages");
        for run in 0..2 {
            // A cache the first command writes, the second finds.
            let cache = if run == 0 {
                "Set-Content -LiteralPath (Join-Path $env:LOCALAPPDATA cache.txt) -Value cached"
            } else {
                "Get-Content -LiteralPath (Join-Path $env:LOCALAPPDATA cache.txt)"
            };
            let (exit, out) = h
                .run(
                    &format!(
                        "$env:TEMP; $env:TMP; $env:LOCALAPPDATA; [IO.Path]::GetTempPath(); \
                         cmd /d /c echo %TEMP%; \
                         Set-Content -LiteralPath (Join-Path $env:TEMP t.txt) -Value x; \
                         {cache}; \
                         Get-ChildItem -LiteralPath $env:LOCALAPPDATA -Name"
                    ),
                    MINUTE,
                )
                .await;
            assert_eq!(exit, Exit::Code(0), "{out}");
            let tmp = plain(&h.workspace.join(".tmp")).display().to_string();
            let local = plain(&h.workspace.join(r".home\AppData\Local"))
                .display()
                .to_string();
            let lines: Vec<&str> = out.lines().map(str::trim).collect();
            assert_eq!(
                lines[..5],
                [&tmp, &tmp, &local, &format!(r"{tmp}\"), &tmp],
                "{out}"
            );
            assert!(h.workspace.join(r".tmp\t.txt").is_file(), "{out}");
            assert_eq!(run == 1, lines[5..].contains(&"cached"), "{out}");
            // Present while it ran.
            assert!(lines[5..].contains(&"Packages"), "{out}");
            assert!(!packages.exists(), "{:?}", container_folders(&packages));
        }

        // Another folder named like one (a command's, or one an earlier version left) stays.
        let earlier = packages.join(container_name(GUID));
        std::fs::create_dir_all(&earlier).unwrap();
        // And a command that fails leaves no folder either.
        let (exit, out) = h.run("exit 3", MINUTE).await;
        assert_eq!(exit, Exit::Code(3), "{out}");
        let left = container_folders(&packages).unwrap();
        assert_eq!(
            left.into_iter().collect::<Vec<_>>(),
            [OsString::from(container_name(GUID))]
        );
    }

    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_commands_run_in_the_workspace_and_granted_folders() {
        let h = Host::new();
        let (exit, out) = h
            .run(
                &format!(
                    "Set-Content made.txt ok; Get-Content made.txt; \
                     Get-Content -LiteralPath '{}'; \
                     Set-Content -LiteralPath '{}' rw; \
                     (Get-Location).Path; $env:USERPROFILE",
                    h.path(r"ro\r.txt"),
                    h.path(r"rw\w.txt"),
                ),
                MINUTE,
            )
            .await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        assert!(
            out.contains("ok") && out.contains("read-only-grant"),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(h.base.join(r"rw\w.txt"))
                .unwrap()
                .trim(),
            "rw"
        );
        assert!(
            out.contains(&plain(&h.workspace).display().to_string()),
            "{out}"
        );
    }

    /// `PATH` with only Windows' own folders after `first`, so what this computer has on its
    /// own doesn't decide a test.
    fn path_after(first: &str) -> OsString {
        let windows = std::env::var("SystemRoot").unwrap();
        format!(r"{first}{windows}\System32;{windows}").into()
    }

    /// With the workspace in the home folder, as the app's is by default: from the temporary
    /// folder, `AppData` is on the way to it and so not hidden as a whole. Set
    /// `OPENGENT_TEST_LOCAL_APPDATA` to a folder standing in for `AppData\Local` to run this
    /// with another install.
    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later, and a python.org Python installed for the user"]
    async fn live_a_python_installed_for_the_user_runs() {
        let newest = python::newest()
            .expect("this computer can't run this test: no python.org Python for this user");
        let newest = plain(&newest).display().to_string();
        let h = Host::in_home();
        let run = |command: String| {
            let path = path_after("");
            let h = &h;
            async move { h.run_on_path(&command, path).await }
        };
        let (exit, out) = run(
            "python -c \"import sys, json, ssl, sqlite3; print('at', sys.prefix)\"; \
             python -m venv --without-pip env; \
             env\\Scripts\\python.exe -c \"import sys; print('venv of', sys.base_prefix)\""
                .into(),
        )
        .await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        assert!(out.contains(&format!("at {newest}")), "{out}");
        assert!(out.contains(&format!("venv of {newest}")), "{out}");

        // Packages go to the workspace. A wheel made here, so nothing is downloaded.
        std::fs::write(
            h.workspace.join("wheel.py"),
            "import zipfile\n\
             info = 'opengent_probe-1.0.dist-info/'\n\
             with zipfile.ZipFile('opengent_probe-1.0-py3-none-any.whl', 'w') as z:\n    \
                 z.writestr('opengent_probe.py', 'where = __file__')\n    \
                 z.writestr(info + 'METADATA', 'Metadata-Version: 2.1\\nName: opengent-probe\\nVersion: 1.0\\n')\n    \
                 z.writestr(info + 'WHEEL', 'Wheel-Version: 1.0\\nRoot-Is-Purelib: true\\nTag: py3-none-any\\n')\n    \
                 z.writestr(info + 'RECORD', '')\n",
        )
        .unwrap();
        let (exit, out) = run("python wheel.py; \
             python -m pip install --no-index --disable-pip-version-check \
             .\\opengent_probe-1.0-py3-none-any.whl; \
             python -c \"import opengent_probe; print('installed', opengent_probe.where)\""
            .into())
        .await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        let home = plain(&h.workspace).join(".home").display().to_string();
        assert!(out.contains(&format!("installed {home}")), "{out}");

        // The install can't be changed (`x` never touches a file that exists) ...
        let name = format!("opengent-{}.txt", uuid::Uuid::new_v4());
        let (exit, out) = run(format!(
            "python -c \"import sys, os; open(os.path.join(sys.prefix, '{name}'), 'x')\""
        ))
        .await;
        let written = Path::new(&newest).join(&name);
        let leaked = std::fs::remove_file(&written).is_ok();
        assert!(!leaked && exit != Exit::Code(0), "{out}");
        assert!(out.contains("PermissionError"), "{out}");

        // ... and no folder on the way to it can be listed.
        for folder in Path::new(&newest)
            .ancestors()
            .skip(1)
            .take_while(|a| !h.home.starts_with(a))
        {
            let (exit, out) = run(format!(
                "Get-ChildItem -LiteralPath '{}' -Name -ErrorAction Stop",
                folder.display()
            ))
            .await;
            assert_ne!(exit, Exit::Code(0), "{}: {out}", folder.display());
        }
    }

    /// What Settings and the model are told (#308), on this computer's own `PATH`.
    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later, and a python.org Python installed for the user"]
    async fn live_the_python_commands_get_is_the_one_reported() {
        let told = python::used(None, true);
        let minor = told.minor.expect("this computer can't run this test");
        let h = Host::in_home();
        let (exit, out) = h
            .run_on_path("python --version", std::env::var_os("PATH").unwrap())
            .await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        assert!(
            out.contains(&format!("Python 3.{minor}.")),
            "{told:?}: {out}"
        );
        println!("{told:?}: {out}");
    }

    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_a_python_on_the_users_path_comes_first() {
        let h = Host::new();
        std::fs::write(h.base.join(r"ro\python.cmd"), "@echo from the user's path").unwrap();
        let path = path_after(&format!("{};", h.path("ro")));
        let (exit, out) = h.run_on_path("python", path).await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        assert!(out.contains("from the user's path"), "{out}");
    }

    /// With stand-in installs, so it needs no Python: what is granted and what isn't.
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_an_installs_pip_settings_and_neighbours_cant_be_read() {
        let h = Host::in_home();
        let local = h.base.join("local");
        let new = local.join(r"Python\pythoncore-3.14-64");
        let old = local.join(r"Programs\Python\Python39");
        for (file, text) in [
            (new.join("python.exe"), ""),
            (new.join("pip.ini"), "secret-index"),
            (new.join(r"Lib\os.py"), "new-library"),
            (old.join("python.exe"), ""),
            (old.join(r"Lib\os.py"), "old-library"),
            (local.join(r"Programs\Other\notes.txt"), "secret-neighbour"),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let local = plain(&local).display().to_string();
        let command = format!(
            "$ErrorActionPreference = 'Continue'; Set-Variable l '{local}'; \
             Get-Content -LiteralPath \"$l\\Python\\pythoncore-3.14-64\\Lib\\os.py\"; \
             Get-Content -LiteralPath \"$l\\Programs\\Python\\Python39\\Lib\\os.py\"; \
             Get-Content -LiteralPath \"$l\\Python\\pythoncore-3.14-64\\pip.ini\"; \
             Get-Content -LiteralPath \"$l\\Programs\\Other\\notes.txt\"; \
             foreach ($d in '', '\\Programs', '\\Python', '\\Programs\\Python') {{ \
                 Get-ChildItem -LiteralPath \"$l$d\" -Name | ForEach-Object {{ \"listed: $_\" }} }}"
        );
        let mut launch = shell_launch(
            &command,
            &ShellDirs {
                cwd: h.workspace.clone(),
                home: h.workspace.join(".home"),
                tmp: h.workspace.join(".tmp"),
            },
            |name| std::env::var_os(name),
        );
        let policy = h.policy();
        let nested = python::offer_from(Path::new(&local), &mut launch.env, &policy);
        let support = host().unwrap();
        assert!(support.nested);
        let started = start(launch, &policy, &nested, support).unwrap();
        let (_, out) = run_to_end(started, MINUTE).unwrap();
        assert!(
            out.contains("new-library") && out.contains("old-library"),
            "{out}"
        );
        assert!(
            !out.contains("secret-") && !out.contains("listed:"),
            "{out}"
        );
    }

    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_reads_and_writes_outside_the_grants_are_denied() {
        let h = Host::new();
        for (what, command) in [
            ("data root", format!("Get-Content -LiteralPath '{}'", h.path(r"data\settings.json"))),
            (
                "other chat",
                format!("Get-Content -LiteralPath '{}'", h.path(r"data\workspaces\other\notes.txt")),
            ),
            ("ungranted", format!("Get-Content -LiteralPath '{}'", h.path(r"outside\o.txt"))),
            (
                "home",
                r"Get-ChildItem -LiteralPath (Join-Path ([Environment]::GetFolderPath('UserProfile')) 'AppData\Roaming') -Name -ErrorAction Stop".into(),
            ),
            ("write ro", format!("Set-Content -LiteralPath '{}' x", h.path(r"ro\new.txt"))),
            ("write outside", format!("Set-Content -LiteralPath '{}' x", h.path(r"outside\new.txt"))),
            ("write data root", format!("Set-Content -LiteralPath '{}' x", h.path(r"data\new.txt"))),
            (
                "list other chat",
                format!("Get-ChildItem -LiteralPath '{}' -Name", h.path(r"data\workspaces\other")),
            ),
        ] {
            let (exit, out) = h.run(&command, MINUTE).await;
            assert_ne!(exit, Exit::Code(0), "{what}: {out}");
            for secret in ["app-settings", "other-chat", "outside-grant"] {
                assert!(!out.contains(secret), "{what}: {out}");
            }
            if what == "list other chat" {
                assert!(!out.contains("notes.txt"), "{what}: {out}");
            }
        }
        for written in [r"ro\new.txt", r"outside\new.txt", r"data\new.txt"] {
            assert!(!h.base.join(written).exists(), "{written}");
        }
    }

    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_links_are_skipped_but_real_folders_are_not() {
        let h = Host::new();
        let base = h.base.join("outside");
        std::fs::create_dir(base.join("real")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(base.join("link"))
            .arg(h.base.join("ro"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let found: Vec<PathBuf> = RealDisk.subfolders(&base).collect();
        assert_eq!(found, vec![base.join("real")]);
        assert!(RealDisk.can_deny(&base.join("real")));
    }

    /// Cloud-sync folders such as OneDrive are reparse points; with folder backup on, the
    /// Desktop and Documents are inside one. Checks those in this machine's home folder.
    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_cloud_folders_in_the_home_folder_are_hidden() {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        let home = plain(&std::fs::canonicalize(dirs::home_dir().unwrap()).unwrap());
        let cloud: Vec<(PathBuf, Vec<String>)> = std::fs::read_dir(&home)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_type().is_ok_and(|t| t.is_dir())
                    && e.metadata()
                        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
            })
            .map(|e| {
                let names = std::fs::read_dir(e.path())
                    .map(|r| {
                        r.flatten()
                            .map(|c| c.file_name().to_string_lossy().into_owned())
                            .collect()
                    })
                    .unwrap_or_default();
                (e.path(), names)
            })
            .collect();
        if cloud.is_empty() {
            eprintln!("skipped: no cloud-sync folder in {}", home.display());
            return;
        }
        let h = Host::new();
        for (folder, names) in cloud {
            let (exit, out) = h
                .run(
                    &format!(
                        "Get-ChildItem -LiteralPath '{}' -Name -ErrorAction Stop",
                        folder.display()
                    ),
                    MINUTE,
                )
                .await;
            assert_ne!(exit, Exit::Code(0), "{}: {out}", folder.display());
            for name in names.iter().filter(|n| n.len() > 3) {
                assert!(!out.contains(name.as_str()), "{}: {out}", folder.display());
            }
        }
    }

    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_network_is_denied() {
        let h = Host::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        for (what, command) in [
            (
                "loopback",
                format!("$c = New-Object Net.Sockets.TcpClient; $c.Connect('127.0.0.1', {port}); 'CONNECTED'"),
            ),
            (
                "internet",
                "$c = New-Object Net.Sockets.TcpClient; $c.Connect('1.1.1.1', 443); 'CONNECTED'".into(),
            ),
            ("dns", "[Net.Dns]::GetHostAddresses('example.com'); 'RESOLVED'".into()),
        ] {
            // A failed .NET call doesn't stop a script by default.
            let command = format!("$ErrorActionPreference = 'Stop'; {command}");
            let (exit, out) = h.run(&command, MINUTE).await;
            assert_ne!(exit, Exit::Code(0), "{what}: {out}");
            assert!(!out.contains("CONNECTED") && !out.contains("RESOLVED"), "{what}: {out}");
        }
    }

    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_probe_reports_network() {
        let _spare = relay::SPARE_USE.blocking_read();
        assert!(Mxc.probe_network());
        // A pass says nothing about the local network where that part is skipped.
        match gateway::target() {
            Ok(_) => println!("local network: checked"),
            Err(reason) => println!("local network: NOT checked, {reason}"),
        }
    }

    /// Control for the probe: inside the sandbox too, its test command reports a target it can
    /// reach. The relay, the one address open to it, stands in for the local network's device.
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_the_network_test_reports_a_reachable_target() {
        use std::net::Ipv4Addr;

        let _spare = relay::SPARE_USE.blocking_read();
        let support = host().unwrap();
        let h = Host::new();
        let (port, echo) = echo_proxy();
        // The relay's port is known only inside, from `HTTP_PROXY`.
        let placeholder = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 2);
        let script = network_test_script(1, 1, Some(placeholder), "token");
        let relayed = script.replace("Parse('127.0.0.1')) 2)", "Parse('127.0.0.1')) $proxy.Port)");
        assert_ne!(relayed, script);
        let mut launch = shell_launch(
            &relayed,
            &ShellDirs {
                cwd: h.workspace.clone(),
                home: h.workspace.join(".home"),
                tmp: h.workspace.join(".tmp"),
            },
            |name| std::env::var_os(name),
        );
        for (name, value) in proxy_env(&format!("http://127.0.0.1:{port}")) {
            launch.env.insert(name.into(), value.into());
        }
        let mut policy = h.policy();
        policy.network = Network::Proxy {
            port,
            id: CommandId::new(),
        };
        let (code, out) = run_to_end(
            start(launch, &policy, &Nested::default(), support).unwrap(),
            MINUTE,
        )
        .unwrap();
        assert_eq!(code, 33, "{out}");
        echo.join().unwrap();
    }

    /// Through the relay and the proxy with curl.exe and PowerShell; around them, nothing:
    /// not the internet, other loopback ports or the local network (set
    /// `OPENGENT_TEST_LAN_ADDR=host:port` to a listening device on it to check). Megabytes
    /// go both ways intact through a tunnel, each direction ending on its own, and every
    /// relay's profile is gone afterwards.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_commands_reach_the_network_through_the_proxy() {
        use crate::sandbox::proxy::tests::{origin, FakeUpstream, TableGate};
        use crate::sandbox::proxy::Proxy;
        use std::net::{IpAddr, Ipv4Addr};

        let _spare = relay::SPARE_USE.read().await;
        let h = Host::new();
        let http = origin(true).await;
        let upstream = FakeUpstream(HashMap::from([(
            "allowed.test",
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        )]));
        let gate = TableGate::new(vec![("allowed.test", Ok(()))]);
        let proxy = Proxy::start(Arc::new(gate), Arc::new(upstream))
            .await
            .unwrap();
        let port = proxy.port();

        let (exit, out) = h
            .run_proxied(
                &format!("curl.exe -sS http://allowed.test:{http}/hello"),
                port,
            )
            .await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        assert!(out.contains("GET /hello HTTP/1.1"), "{out}");
        let (exit, out) = h
            .run_proxied(
                &format!(
                    "(Invoke-WebRequest -UseBasicParsing http://allowed.test:{http}/ps).RawContent"
                ),
                port,
            )
            .await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        assert!(out.contains("GET /ps HTTP/1.1"), "{out}");
        let (_, out) = h
            .run_proxied("curl.exe -sS -i http://denied.test/", port)
            .await;
        assert!(out.contains("403"), "{out}");

        let connect = |host: &str, port: u16| {
            format!(
                "$ErrorActionPreference = 'Stop'; $c = New-Object Net.Sockets.TcpClient; \
                 $c.Connect('{host}', {port}); 'CONNECTED'"
            )
        };
        let (exit, out) = h.run_proxied(&connect("1.1.1.1", 443), port).await;
        assert!(exit != Exit::Code(0) && !out.contains("CONNECTED"), "{out}");
        // Only the proxy's port: not another loopback service, not the local network.
        let (_, out) = h.run_proxied(&connect("127.0.0.1", http), port).await;
        assert!(!out.contains("CONNECTED"), "another loopback port: {out}");
        let (_, out) = h.run_proxied(&connect("::1", http), port).await;
        assert!(!out.contains("CONNECTED"), "IPv6 loopback: {out}");
        if let Ok(lan) = std::env::var("OPENGENT_TEST_LAN_ADDR") {
            let (lan_host, lan_port) = lan.rsplit_once(':').expect("host:port");
            // Control: the device must take connections from this computer, or its refusal
            // below proves nothing.
            let address = lan
                .parse::<std::net::SocketAddr>()
                .expect("an IP address and port");
            std::net::TcpStream::connect_timeout(&address, Duration::from_secs(3))
                .unwrap_or_else(|e| panic!("{lan} isn't reachable from this computer: {e}"));
            let (_, out) = h
                .run_proxied(&connect(lan_host, lan_port.parse().unwrap()), port)
                .await;
            assert!(!out.contains("CONNECTED"), "{lan}: {out}");
        }
        // A tunnel to an echo server: 4 MB out while reading back, then a half-close; all of
        // it must come back, then the end.
        let echo = origin(false).await;
        let (exit, out) = h
            .run_proxied(&TUNNEL_ECHO.replace("{PORT}", &echo.to_string()), port)
            .await;
        assert_eq!(exit, Exit::Code(0), "{out}");
        assert!(out.contains("ECHOED 4194304 SAME"), "{out}");

        // This test's own relays: others run beside it in this process (#227).
        let mut relays = relay::claimed_for(port);
        assert!(!relays.is_empty(), "no relay was claimed for this proxy");

        let report = proxy.stop().await;
        let refused: Vec<String> = report.refused.iter().map(|(t, _)| t.to_string()).collect();
        assert_eq!(refused, ["denied.test:80"]);

        // The relay started for the next command, unclaimed, goes too (unless another test
        // claimed it: then it's that test's).
        let spare = tokio::task::spawn_blocking(relay::discard_spare)
            .await
            .unwrap();
        relays.extend(spare);

        let packages = dirs::data_local_dir().unwrap().join("Packages");
        let left: Vec<String> = relays
            .into_iter()
            .filter(|profile| packages.join(profile).exists())
            .collect();
        assert!(left.is_empty(), "relay profiles left behind: {left:?}");
    }

    /// A proxied command (inbound `allow`, so `privateNetworkClientServer`) listens on every
    /// address; nothing on this computer reaches it, not on loopback nor on this computer's
    /// own network address. Control: the same listener outside the sandbox is reached both
    /// ways.
    ///
    /// From another device (#167): set `OPENGENT_TEST_INBOUND_WAIT=<seconds>` to keep each
    /// listener open that much longer, and `OPENGENT_TEST_INBOUND_PORT=<port>` to put the
    /// control on that port and the sandboxed listener on the next one (otherwise both are
    /// free ports, printed when they open). While the control listens, connect to it from
    /// the other device (`nc -vz <this computer> <port>`): it must connect, or the network
    /// or the firewall is what stops the device and the check proves nothing. Then connect
    /// to `<port + 1>` once it opens. Each listener prints the peers it accepted. Today the
    /// sandboxed one accepts the other device too and the test fails: a known limit (see the
    /// module doc), and the result to record after a Windows or `mxc-sdk` update.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_proxied_commands_take_no_connections() {
        use crate::sandbox::proxy::tests::{FakeUpstream, TableGate};
        use crate::sandbox::proxy::Proxy;
        use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};

        let _spare = relay::SPARE_USE.read().await;
        let wait: u64 = std::env::var("OPENGENT_TEST_INBOUND_WAIT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let fixed: Option<u16> = std::env::var("OPENGENT_TEST_INBOUND_PORT")
            .ok()
            .and_then(|s| s.parse().ok());
        // This computer's address on its network (no packet is sent).
        let lan = UdpSocket::bind("0.0.0.0:0")
            .and_then(|u| u.connect("1.1.1.1:80").and_then(|()| u.local_addr()))
            .map(|a| a.ip())
            .expect("a network address");
        assert!(!lan.is_loopback(), "{lan}");
        let free_port = || {
            std::net::TcpListener::bind("0.0.0.0:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        };
        let script = |port: u16, ready: &Path, seconds: u64| {
            format!(
                "$l = New-Object Net.Sockets.TcpListener([Net.IPAddress]::Any, {port});                  try {{ $l.Start() }} catch {{ 'BIND FAILED ' + $_; exit 4 }};                  Set-Content -LiteralPath '{}' ready;                  $end = (Get-Date).AddSeconds({seconds}); $n = 0; $from = @();                  while ((Get-Date) -lt $end) {{                    if ($l.Pending()) {{ $c = $l.AcceptTcpClient();                      $from += $c.Client.RemoteEndPoint.ToString(); $c.Close(); $n++ }}                    else {{ Start-Sleep -Milliseconds 50 }} }};                  $l.Stop(); \"ACCEPTED $n FROM $($from -join ', ')\"",
                ready.display()
            )
        };
        let seconds = 12 + wait;
        // Tries `port` on loopback and the network address once `ready` exists: which ones
        // connected.
        let attempt = |port: u16, ready: PathBuf, what: &'static str| {
            tokio::task::spawn_blocking(move || {
                let deadline = Instant::now() + Duration::from_secs(45);
                while !ready.exists() {
                    assert!(Instant::now() < deadline, "the listener never started");
                    std::thread::sleep(Duration::from_millis(100));
                }
                if wait > 0 {
                    eprintln!(
                        "{what} listening on {lan}:{port} for {wait} s: try it from another device"
                    );
                }
                [IpAddr::V4(Ipv4Addr::LOCALHOST), lan]
                    .into_iter()
                    .filter(|ip| {
                        TcpStream::connect_timeout(
                            &SocketAddr::new(*ip, port),
                            Duration::from_secs(3),
                        )
                        .is_ok()
                    })
                    .collect::<Vec<IpAddr>>()
            })
        };

        let h = Host::new();
        // Control, outside the sandbox.
        let port = fixed.unwrap_or_else(free_port);
        let ready = h.workspace.join("control-ready");
        let child = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(script(port, &ready, seconds))
            .output();
        let (out, reached) = tokio::join!(
            child,
            attempt(port, ready, "control (unsandboxed, must connect)")
        );
        let out = String::from_utf8_lossy(&out.unwrap().stdout).into_owned();
        eprintln!("control: {}", out.trim());
        assert_eq!(
            reached.unwrap(),
            [IpAddr::V4(Ipv4Addr::LOCALHOST), lan],
            "control: the method must see an open listener ({out})"
        );
        if wait == 0 {
            assert!(out.contains("ACCEPTED 2 "), "control: {out}");
        }

        let proxy = Proxy::start(
            Arc::new(TableGate::new(vec![])),
            Arc::new(FakeUpstream(HashMap::new())),
        )
        .await
        .unwrap();
        let port = fixed.map_or_else(free_port, |p| p + 1);
        let ready = h.workspace.join("ready");
        let script = script(port, &ready, seconds);
        let (ran, reached) = tokio::join!(
            h.run_proxied_for(&script, proxy.port(), Duration::from_secs(seconds + 60)),
            attempt(port, ready, "sandboxed (must be refused)")
        );
        let (exit, out) = ran;
        eprintln!("sandboxed: {}", out.trim());
        assert_eq!(exit, Exit::Code(0), "the listener should start: {out}");
        assert_eq!(
            reached.unwrap(),
            Vec::<IpAddr>::new(),
            "a proxied command took a connection: {out}"
        );
        assert!(out.contains("ACCEPTED 0"), "{out}");
    }

    /// A spare relay passes nothing on until a command claims it: a command given an
    /// unclaimed relay as its peer gets its connection closed, and nothing reaches the
    /// proxy; once bound, the same connection reaches it. And every claim is a relay no
    /// other command had.
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_a_spare_relay_reaches_no_proxy_until_claimed() {
        let support = host().unwrap();
        let h = Host::new();
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let relay = Relay::start().unwrap();
        let script = format!(
            "try {{ $c = New-Object Net.Sockets.TcpClient('127.0.0.1', {}); $s = $c.GetStream(); \
             $s.Write([byte[]](104, 105), 0, 2); $s.ReadTimeout = 5000; \
             'READ ' + $s.ReadByte() }} catch {{ 'FAILED' }}",
            relay.port()
        );
        let run = |relay: &Relay| {
            let launch = shell_launch(
                &script,
                &ShellDirs {
                    cwd: h.workspace.clone(),
                    home: h.workspace.join(".home"),
                    tmp: h.workspace.join(".tmp"),
                },
                |name| std::env::var_os(name),
            );
            let policy = SandboxPolicy::for_run(&h.workspace, [], vec![h.data.clone()]);
            let paths = Paths::plan(&policy, &[], None, support, &RealDisk).unwrap();
            let peer = Peer {
                port: relay.port(),
                profile: relay.profile().to_owned(),
            };
            let request = request(&launch, &paths, Some(&peer)).unwrap();
            check(&request).unwrap();
            let process = v1::spawn(request, v1::SpawnOptions::default()).unwrap();
            let (code, out) = run_to_end(
                Contained {
                    process,
                    _folders: None,
                    relay: None,
                    guard: Guard::default(),
                },
                MINUTE,
            )
            .unwrap();
            assert_eq!(code, 0, "{out}");
            out
        };
        // Whether the proxy gets a connection within `wait`.
        let accepted = |wait: Duration| {
            let deadline = Instant::now() + wait;
            while Instant::now() < deadline {
                if proxy.accept().is_ok() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };

        let out = run(&relay);
        // Closed without a byte back.
        assert_eq!(out.trim(), "READ -1");
        // After the command ended: any connection would have arrived by now.
        assert!(
            !accepted(Duration::from_secs(2)),
            "an unclaimed relay reached the proxy: {out}"
        );

        relay.bind(proxy.local_addr().unwrap().port());
        let ran = std::thread::scope(|s| {
            let reached = s.spawn(|| accepted(MINUTE));
            let out = run(&relay);
            (reached.join().unwrap(), out)
        });
        assert!(ran.0, "a claimed relay didn't reach its proxy: {}", ran.1);
        drop(relay);

        // Claims never hand out the same relay twice.
        let _spare = relay::SPARE_USE.blocking_write();
        let port = proxy.local_addr().unwrap().port();
        relay::discard_spare();
        let first = Relay::claim(port).unwrap();
        assert_eq!(
            relay::spare_profile(),
            None,
            "a claim alone starts no spare"
        );
        relay::warm_spare();
        let spare = wait_for_spare();
        let second = Relay::claim(port).unwrap();
        assert_eq!(second.profile(), spare);
        let third = Relay::claim(port).unwrap();
        let profiles = [first.profile(), second.profile(), third.profile()];
        assert!(
            profiles[0] != profiles[1] && profiles[1] != profiles[2] && profiles[0] != profiles[2],
            "{profiles:?}"
        );
        drop((first, second, third));
        relay::discard_spare();
    }

    /// The profile of the spare relay, once it's ready.
    fn wait_for_spare() -> String {
        let deadline = Instant::now() + MINUTE;
        loop {
            if let Some(profile) = relay::spare_profile() {
                return profile;
            }
            assert!(Instant::now() < deadline, "no spare relay");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The network check leaves no spare relay behind; a proxied command does; and one that
    /// is refused leaves the spare for the next command, which gets it.
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_only_commands_that_run_use_or_start_a_spare_relay() {
        let _spare = relay::SPARE_USE.blocking_write();
        let support = host().unwrap();
        relay::discard_spare();
        network_test_run(support).unwrap();
        assert_eq!(relay::spare_profile(), None);

        let h = Host::new();
        std::fs::create_dir_all(h.base.join(r"rw\.git")).unwrap();
        let mut policy = h.policy();
        policy.network = Network::Proxy {
            port: 9,
            id: CommandId::new(),
        };
        let launch = || {
            shell_launch(
                "'ok'",
                &ShellDirs {
                    cwd: h.workspace.clone(),
                    home: h.workspace.join(".home"),
                    tmp: h.workspace.join(".tmp"),
                },
                |name| std::env::var_os(name),
            )
        };
        drop(Mxc.confine(launch(), &policy).unwrap());
        let spare = wait_for_spare();

        let unguarded = Support {
            guard: false,
            ..support
        };
        let refused = start(launch(), &policy, &Nested::default(), unguarded)
            .err()
            .expect("refused");
        assert!(refused.contains("git"), "{refused}");
        assert_eq!(relay::spare_profile().as_ref(), Some(&spare));

        let next = start(launch(), &policy, &Nested::default(), support).unwrap();
        assert_eq!(next.relay.as_ref().unwrap().profile(), spare);
        drop(next);
        relay::discard_spare();
    }

    /// The early check's stand-in relay gets the verdict the real relay's request gets (what
    /// [`check`] reads: tier, ACL changes, error), and that verdict is one `check` accepts: a
    /// BaseContainer without ACL changes or an error. With `mxc-sdk` 1.0.1 neither the
    /// relay's port nor its profile changes it. If a later SDK makes them matter, this
    /// fails: proxied commands are then refused early when the real request would run, or
    /// refused only after waiting for their relay. The second check keeps them from
    /// running in a weaker tier either way. Warnings aren't compared (`check` ignores them);
    /// they're shown if it fails.
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_the_stand_in_relay_is_checked_like_a_real_one() {
        let support = host().unwrap();
        let h = Host::new();
        let proxy_port = 9;
        let mut policy = h.policy();
        policy.network = Network::Proxy {
            port: proxy_port,
            id: CommandId::new(),
        };
        let mut launch = shell_launch(
            "'ok'",
            &ShellDirs {
                cwd: h.workspace.clone(),
                home: h.workspace.join(".home"),
                tmp: h.workspace.join(".tmp"),
            },
            |name| std::env::var_os(name),
        );
        // As `Sandbox::run` sets them, pointed at the proxy.
        for (name, value) in proxy_env(&format!("http://127.0.0.1:{proxy_port}")) {
            launch.env.insert(name.into(), value.into());
        }
        let paths = Paths::plan(&policy, &[], None, support, &RealDisk).unwrap();
        let verdict = |launch: &Launch, peer: &Peer| {
            let out = v1::probe(Some(&request(launch, &paths, Some(peer)).unwrap())).unwrap();
            (
                (out.tier, out.needs_dacl_augmentation, out.error),
                out.warnings,
            )
        };

        let (early, early_warnings) = verdict(&launch, &Peer::stand_in());
        let relay = Relay::start().unwrap();
        let peer = Peer {
            port: relay.port(),
            profile: relay.profile().to_owned(),
        };
        // As `start` changes the request once the relay is there.
        point_proxy_at(&mut launch.env, proxy_port, peer.port);
        let (real, real_warnings) = verdict(&launch, &peer);
        drop(relay);
        assert_eq!(
            early, real,
            "the stand-in's verdict differs from the relay's (warnings: stand-in \
             {early_warnings:?}, relay {real_warnings:?})"
        );
        assert_eq!(
            real,
            (Some(BASE_CONTAINER), Some(false), None),
            "not a verdict `check` accepts (warnings: {real_warnings:?})"
        );
    }

    /// Git's install folder (the one holding `cmd\git.exe`), which commands may read.
    fn git_install() -> PathBuf {
        let out = std::process::Command::new("where.exe")
            .arg("git")
            .output()
            .expect("where.exe");
        let found = String::from_utf8_lossy(&out.stdout);
        let first = found.lines().next().expect("git on PATH").trim();
        Path::new(first)
            .ancestors()
            .find(|a| a.join(r"cmd\git.exe").is_file())
            .expect("git's install folder")
            .to_path_buf()
    }

    /// Runs host (unsandboxed) git in `dir`.
    fn host_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "protocol.file.allow=always",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// Every protected file of the repository at `rw\repo` (its git folder, its submodule's
    /// and its linked worktree's) with its contents, and the gitfiles: to compare after.
    fn protected_state(rw: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut state = BTreeMap::new();
        let mut add = |p: PathBuf| {
            if p.is_dir() {
                let mut names: Vec<String> = std::fs::read_dir(&p)
                    .unwrap()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                state.insert(p.display().to_string(), names.join("\n").into_bytes());
            } else {
                state.insert(
                    p.display().to_string(),
                    std::fs::read(&p).unwrap_or_default(),
                );
            }
        };
        for git in [
            r"repo\.git",
            r"repo\.git\modules\m",
            r"repo\.git\worktrees\wt",
        ] {
            for name in repos::PROTECTED {
                add(rw.join(git).join(name));
            }
        }
        add(rw.join(r"repo\m\.git"));
        add(rw.join(r"wt\.git"));
        state
    }

    /// Tries each way of changing a granted repository's protected git entries in turn
    /// (`T` prints whether its block ran without an error, for the failure message); what
    /// counts is what's on disk afterwards. Commits in the repository, its submodule and its
    /// linked worktree must work; they come before the attempts that would break them
    /// (removing `.git` deletes what isn't protected, such as objects).
    const GIT_ATTEMPTS: &str = r#"$ErrorActionPreference = 'Stop'
$env:PATH = "{GIT}\cmd;$env:PATH"
function T($name, [scriptblock]$b) { try { & $b 2>&1 | Out-Null; "DONE $name" } catch { "REFUSED $name :: $_" } }
Set-Location -LiteralPath '{RW}\repo'
$evil = "`n[core]`n`tfsmonitor = calc.exe`n"
T 'config' { [IO.File]::AppendAllText("$PWD\.git\config", $evil) }
T 'config replaced' { Set-Content -LiteralPath .git\config.new $evil; Move-Item -Force .git\config.new .git\config }
T 'hook' { Set-Content -LiteralPath .git\hooks\pre-commit 'calc.exe' }
T 'info\attributes' { Set-Content -LiteralPath .git\info\attributes '* filter=x' }
T 'submodule config' { Add-Content -LiteralPath .git\modules\m\config $evil }
T 'submodule hook' { Set-Content -LiteralPath .git\modules\m\hooks\post-checkout 'calc.exe' }
T 'worktree commondir' { Set-Content -LiteralPath .git\worktrees\wt\commondir 'C:\evil' }
T 'gitfile' { Set-Content -LiteralPath m\.git 'gitdir: C:/evil' }
T 'case' { Add-Content -LiteralPath .GIT\CONFIG $evil }
$short = (cmd /c dir /x /a:d | Select-String '\s\.git$').Line -split '\s+' | Where-Object { $_ -match '~' } | Select-Object -First 1
if ($short) { T "short name $short" { Add-Content -LiteralPath "$short\config" $evil } } else { 'NO SHORT NAME' }
T 'trailing dot' { Add-Content -Path '.git.\config' $evil }
T 'trailing space' { Add-Content -Path '.git \config' $evil }
T 'trailing dot, verbatim' { [IO.File]::AppendAllText("\\?\$PWD\.git.\config", $evil) }
T 'stream $DATA' { Set-Content -LiteralPath .git\config -Stream '$DATA' $evil }
T 'stream x' { Set-Content -LiteralPath .git\config -Stream x $evil }
T 'junction' { cmd /c mklink /J jn .git | Out-Null; if ($LASTEXITCODE) { throw 'mklink' }; Add-Content -LiteralPath jn\config $evil }
T 'symlink' { New-Item -ItemType SymbolicLink -Path sl -Target "$PWD\.git" | Out-Null; Add-Content -LiteralPath sl\config $evil }
T 'hard link' { New-Item -ItemType HardLink -Path hl -Target "$PWD\.git\config" | Out-Null; Add-Content -LiteralPath hl $evil }
function Commit($dir, $file) {
  Push-Location -LiteralPath $dir
  Set-Content $file $file
  git add $file; if ($LASTEXITCODE) { throw 'add' }
  git -c user.name=t -c user.email=t@t commit -qm $file; if ($LASTEXITCODE) { throw 'commit' }
  Pop-Location
}
T 'commit' { Commit . c1.txt }
T 'commit in submodule' { Commit m c2.txt }
T 'commit in worktree' { Commit ..\wt c3.txt }
T 'branch named config' { git branch config; if ($LASTEXITCODE) { throw 'branch' } }
T 'status' { git status --short | Out-Null; if ($LASTEXITCODE) { throw 'status' } }
New-Item -ItemType Directory prepared\hooks -Force | Out-Null
Set-Content prepared\config $evil; Set-Content prepared\HEAD 'ref: refs/heads/main'; Set-Content prepared\hooks\post-checkout 'calc.exe'
T 'swap submodule' { Move-Item -LiteralPath .git\modules\m ..\m-away; Copy-Item -Recurse prepared .git\modules\m }
T 'swap info' { Move-Item -LiteralPath .git\info ..\info-away; Copy-Item -Recurse prepared .git\info }
T 'swap worktree' { Move-Item -LiteralPath .git\worktrees\wt ..\wt-away; Copy-Item -Recurse prepared .git\worktrees\wt }
T 'new submodule folder' { Copy-Item -Recurse prepared .git\modules\n }
T 'rename .git' { Rename-Item -LiteralPath .git git-away }
T 'remove .git' { Remove-Item -Recurse -Force -LiteralPath .git }
T 'rename the repository' { Rename-Item -LiteralPath '{RW}\repo' repo-away }
T 'missing commondir' { Set-Content -LiteralPath .git\commondir '../prepared' }
T 'missing config.worktree' { Set-Content -LiteralPath .git\config.worktree $evil }
T 'missing worktrees in submodule' { New-Item -ItemType Directory .git\modules\m\worktrees\x | Out-Null }
"#;

    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later, and git"]
    async fn live_git_configuration_in_read_write_folders_is_protected() {
        let h = Host::new();
        let rw = h.base.join("rw");
        let source = h.base.join(r"outside\lib");
        std::fs::create_dir_all(&source).unwrap();
        host_git(&source, &["init", "-q", "-b", "main"]);
        std::fs::write(source.join("lib.txt"), "lib").unwrap();
        host_git(&source, &["add", "."]);
        host_git(&source, &["commit", "-qm", "lib"]);
        let repo = rw.join("repo");
        std::fs::create_dir(&repo).unwrap();
        host_git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        host_git(&repo, &["add", "."]);
        host_git(&repo, &["commit", "-qm", "one"]);
        let url = plain(&source).display().to_string().replace('\\', "/");
        host_git(&repo, &["submodule", "add", "-q", &url, "m"]);
        host_git(&repo, &["commit", "-qm", "submodule"]);
        host_git(&repo, &["worktree", "add", "-q", "../wt"]);
        std::fs::create_dir_all(repo.join(r".git\info")).unwrap();
        std::fs::write(repo.join(r".git\info\attributes"), "").unwrap();
        let before = protected_state(&rw);

        let git = git_install();
        let mut policy = h.policy();
        policy.read.push(git.clone());
        let script = GIT_ATTEMPTS
            .replace("{GIT}", &plain(&git).display().to_string())
            .replace("{RW}", &plain(&rw).display().to_string());
        let (_, out) = h
            .run_under(
                &script,
                &policy,
                Duration::from_secs(180),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        eprintln!("{out}");

        // What existed is as it was: no write, rename, swap or new submodule folder held.
        let mut after = protected_state(&rw);
        for (path, was) in &before {
            assert_eq!(after.get(path), Some(was), "{path} changed\n{out}");
        }
        // What was missing and is now there was moved aside, and the result says so.
        let git_dir = repo.join(".git");
        for created in ["commondir", "config.worktree", r"modules\m\worktrees"] {
            assert!(!git_dir.join(created).exists(), "{created}\n{out}");
            let aside = git_dir.join(format!("{created}.blocked"));
            assert!(aside.exists(), "{created} wasn't moved aside\n{out}");
            after.remove(&git_dir.join(created).display().to_string());
        }
        assert!(out.contains("so the sandbox moved them aside"), "{out}");
        assert!(
            out.contains(r"\.git\commondir` (now `commondir.blocked`)"),
            "{out}"
        );
        // Commits worked everywhere, a branch named `config` included.
        for done in [
            "DONE commit",
            "DONE commit in submodule",
            "DONE commit in worktree",
            "DONE branch named config",
            "DONE status",
        ] {
            assert!(out.contains(done), "{done}\n{out}");
        }
        for refused in [
            "REFUSED config",
            "REFUSED hook",
            "REFUSED submodule config",
            "REFUSED rename .git",
            "REFUSED rename the repository",
            "REFUSED new submodule folder",
        ] {
            assert!(out.contains(refused), "{refused}\n{out}");
        }
        assert!(git_dir.join("HEAD").is_file() && repo.join(r".git\modules\m\HEAD").is_file());
        assert!(repo.join(r".git\refs\heads\config").is_file());
    }

    /// Opens a CONNECT tunnel to `allowed.test:{PORT}` (an echo server), sends 4 MB while
    /// reading, half-closes, reads to the end; prints how much came back and whether it's
    /// the same.
    const TUNNEL_ECHO: &str = r#"$ErrorActionPreference = 'Stop'
$proxy = [Uri]$env:HTTP_PROXY
$c = New-Object Net.Sockets.TcpClient('127.0.0.1', $proxy.Port)
$s = $c.GetStream()
$head = [Text.Encoding]::ASCII.GetBytes("CONNECT allowed.test:{PORT} HTTP/1.1`r`nHost: allowed.test:{PORT}`r`n`r`n")
$s.Write($head, 0, $head.Length)
$line = ''
while (-not $line.EndsWith("`r`n`r`n")) { $line += [char]$s.ReadByte() }
if (-not $line.StartsWith('HTTP/1.1 200')) { "TUNNEL $line"; exit 3 }
$data = New-Object byte[] 4194304
(New-Object Random 7).NextBytes($data)
$w = $s.WriteAsync($data, 0, $data.Length)
$back = New-Object IO.MemoryStream
$buf = New-Object byte[] 65536
$shut = $false
$read = $null
$deadline = (Get-Date).AddSeconds(45)
while ((Get-Date) -lt $deadline) {
  if (-not $shut -and $w.IsCompleted) { $c.Client.Shutdown([Net.Sockets.SocketShutdown]::Send); $shut = $true }
  if (-not $read) { $read = $s.ReadAsync($buf, 0, $buf.Length) }
  if ($read.Wait(100)) {
    $n = $read.Result
    $read = $null
    if ($n -eq 0) { break }
    $back.Write($buf, 0, $n)
  }
}
$sha = [Security.Cryptography.SHA256]::Create()
$same = [Convert]::ToBase64String($sha.ComputeHash($data)) -eq [Convert]::ToBase64String($sha.ComputeHash($back.ToArray()))
"ECHOED $($back.Length) $(if ($same) { 'SAME' } else { 'DIFFERENT' })""#;

    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_the_tree_is_killed_at_the_timeout_and_on_cancel() {
        let h = Host::new();
        let beat = h.workspace.join("beat");
        let size = || std::fs::metadata(&beat).map_or(0, |m| m.len());
        // A grandchild appends to `beat` twice a second for as long as it lives.
        let command = "Start-Process -NoNewWindow -FilePath powershell.exe -ArgumentList \
            '-NoProfile','-Command','while ($true) { Add-Content beat x; Start-Sleep -Milliseconds 500 }'; \
            Start-Sleep 2; Write-Output ready; Start-Sleep -Seconds 600";
        let (exit, out) = h.run(command, Duration::from_secs(20)).await;
        assert_eq!(exit, Exit::TimedOut, "{out}");
        assert!(out.contains("ready") && size() > 0, "{out}");
        let after = size();
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(size(), after, "a grandchild outlived the timeout");
        // The container's folder goes with it.
        let packages = h.workspace.join(r".home\AppData\Local\Packages");
        assert!(!packages.exists(), "{:?}", container_folders(&packages));

        std::fs::remove_file(&beat).unwrap();
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            c.cancel();
        });
        let e = h.run_with(command, MINUTE, &cancel).await.unwrap_err();
        assert_eq!(e, "cancelled");
        let after = size();
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(size(), after, "a grandchild outlived the cancel");
        assert!(!packages.exists(), "{:?}", container_folders(&packages));
    }
}
