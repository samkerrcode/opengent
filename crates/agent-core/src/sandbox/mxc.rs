//! The Windows backend: each command starts in a BaseContainer, the kernel-enforced process
//! sandbox of Windows 11 24H2 and later (`CreateProcessSecurityEnvironment`), through
//! Microsoft's MXC SDK (`mxc-sdk`), which starts the process itself.
//!
//! A BaseContainer refuses every file access its request doesn't grant. What a confined
//! command may do:
//! - read and write the workspace and read-write folders; read the read-only folders and the
//!   system's program folders (`Program Files`, `Program Files (x86)`, `ProgramData`, and
//!   Windows itself, which every container reads); nothing else on disk;
//! - list names but not read contents on the drives those folders are on: the drive roots
//!   are "enumerable" (Node's `realpath` and PowerShell look them up), which the SDK applies
//!   to everything below them. So that the names in the user's home folder and the app's
//!   data root stay private too, each folder beside the way to a granted folder (the home
//!   folder's other children, OneDrive's among them, and other chats' workspaces) is denied
//!   outright, up to [`MAX_HIDDEN`], the home folder's and the data root's first;
//! - no network, in or out, the host's loopback included. With a proxy
//!   ([`Network::Proxy`]), one outbound rule: TCP to the proxy's port on `127.0.0.1`, and
//!   nothing else (egress denied by default, inbound denied, so no
//!   `privateNetworkClientServer`). The host's loopback is opened for that rule to apply to
//!   (an AppContainer can't reach loopback at all otherwise); the egress filter still holds
//!   every other loopback port. MXC's own proxy mode isn't used: it requires inbound and
//!   host-loopback `allow` with no egress rules, which opens every loopback port and the
//!   local network, or an AppContainer identity for the proxy. `probe_network` checks the
//!   rule holds (the proxy's port reachable, another loopback port and the internet not)
//!   before any command gets it; the proxy's variables are set by the runner;
//! - no clipboard and no input into other windows.
//!
//! Every process the command starts stays in the container and its job object, which is
//! killed when the command ends.
//!
//! On hosts without a usable BaseContainer the SDK falls back to AppContainer tiers, the
//! last of which adds entries to host folders' ACLs for the run. This backend never runs
//! those: `probe` and every run check the exact request with the SDK (`v1::probe`, which
//! shares the spawn's tier selection) and refuse it unless it runs in a BaseContainer without
//! ACL changes. A host that can't is `Unavailable`, which leaves the user's unsandboxed
//! opt-in.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use mxc_sdk::v1;

use super::exec::plain;
use super::{
    shell_launch, Confined, Launch, Network, Probe, SandboxBackend, SandboxPolicy, ShellDirs,
    Started,
};

/// Most folders denied in one request. Each adds about a millisecond to a command's start
/// (measured: 290 → +0.2 s, 1,800 → +2 s); past this, the remaining names stay listable.
const MAX_HIDDEN: usize = 512;

/// Environment variables naming the system's program folders, which commands may read.
const SYSTEM_READ: &[&str] = &["ProgramFiles", "ProgramFiles(x86)", "ProgramData"];

/// The tier `v1::probe` reports for a BaseContainer.
const BASE_CONTAINER: &str = "base-container";

/// Windows' BaseContainer through the MXC SDK.
pub struct Mxc;

impl SandboxBackend for Mxc {
    fn name(&self) -> &'static str {
        "mxc"
    }

    fn probe(&self) -> Probe {
        match host() {
            Ok(_) => Probe::Enforced,
            Err(reason) => Probe::Unavailable {
                reason: reason.clone(),
            },
        }
    }

    fn confine(&self, launch: Launch, policy: &SandboxPolicy) -> Result<Confined, String> {
        let support = *host().as_ref().map_err(Clone::clone)?;
        Ok(Confined::Started(Box::new(start(launch, policy, support)?)))
    }

    /// Runs a test command with a proxy rule: it must reach a listener standing in for the
    /// proxy, and must reach neither another loopback listener nor the internet directly
    /// (which proves nothing offline, where it fails anyway).
    fn probe_network(&self) -> bool {
        let Ok(support) = host() else {
            return false;
        };
        match network_test_run(*support) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "the Windows sandbox's network check failed");
                false
            }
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
}

/// The host check, once per process: the SDK's facts, then a test command under a real
/// request that must be confined.
fn host() -> &'static Result<Support, String> {
    static HOST: OnceLock<Result<Support, String>> = OnceLock::new();
    HOST.get_or_init(|| {
        let out = v1::probe(None)
            .map_err(|e| format!("Windows' process sandbox couldn't be checked ({e})"))?;
        if !out.probes.base_container_api_present {
            return Err(
                "Windows' process sandbox (BaseContainer) needs Windows 11 version 24H2 or later"
                    .into(),
            );
        }
        let support = Support {
            deny: out.probes.base_container_supports_deny_paths,
            enumerate: out.probes.base_container_supports_enumerate_paths,
        };
        test_run(support).map_err(|e| format!("Windows' process sandbox isn't working: {e}"))?;
        Ok(support)
    })
}

/// Runs a PowerShell command, as every run does, in a folder inside a denied one (as a
/// workspace is inside the data root): it must be able to write there, and must not read a
/// file beside it.
fn test_run(support: Support) -> Result<(), String> {
    let base =
        std::env::temp_dir().join(format!("opengent-sandbox-probe-{}", uuid::Uuid::new_v4()));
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
        let (code, output) = run_to_end(start(launch, &policy, support)?, Duration::from_secs(60))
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

/// The network test command: `{PORT}`, `{OTHER}` and `{TOKEN}` are filled in. Exit 30: the
/// proxy couldn't be reached; 31: the internet could; 32: another loopback port could.
const NETWORK_TEST: &str = r#"$ErrorActionPreference = 'Stop'
try {
  $c = New-Object Net.Sockets.TcpClient
  $c.Connect('127.0.0.1', {PORT})
  $b = [Text.Encoding]::ASCII.GetBytes("{TOKEN}`n")
  $c.GetStream().Write($b, 0, $b.Length)
  $c.Close()
} catch { exit 30 }
try {
  $o = New-Object Net.Sockets.TcpClient
  $r = $o.BeginConnect('127.0.0.1', {OTHER}, $null, $null)
  if ($r.AsyncWaitHandle.WaitOne(3000) -and $o.Connected) { exit 32 }
} catch {}
try {
  $d = New-Object Net.Sockets.TcpClient
  $r = $d.BeginConnect('1.1.1.1', 443, $null, $null)
  if ($r.AsyncWaitHandle.WaitOne(3000) -and $d.Connected) { exit 31 }
} catch {}
exit 0"#;

fn network_test_run(support: Support) -> Result<(), String> {
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
        .map_err(|e| format!("its test listener couldn't start ({e})"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("its test listener has no address ({e})"))?
        .port();
    // Another loopback service, which the command must not reach.
    let other = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("its second test listener couldn't start ({e})"))?;
    let other_port = other
        .local_addr()
        .map_err(|e| format!("its second test listener has no address ({e})"))?
        .port();
    let token = uuid::Uuid::new_v4().to_string();
    // Accepts one connection for up to a minute and reads its first line.
    let accepted = std::thread::spawn(move || -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let mut line = String::new();
                    let _ = BufReader::new(stream).take(256).read_line(&mut line);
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

    let base = std::env::temp_dir().join(format!(
        "opengent-sandbox-network-probe-{}",
        uuid::Uuid::new_v4()
    ));
    let result = (|| -> Result<(), String> {
        std::fs::create_dir_all(&base)
            .map_err(|e| format!("its test folder couldn't be made ({e})"))?;
        let ws = std::fs::canonicalize(&base)
            .map_err(|e| format!("its test folder couldn't be found ({e})"))?;
        let script = NETWORK_TEST
            .replace("{PORT}", &port.to_string())
            .replace("{OTHER}", &other_port.to_string())
            .replace("{TOKEN}", &token);
        let launch = shell_launch(
            &script,
            &ShellDirs {
                cwd: ws.clone(),
                home: ws.clone(),
                tmp: ws.clone(),
            },
            |name| std::env::var_os(name),
        );
        let mut policy = SandboxPolicy::for_run(&ws, [], vec![]);
        policy.network = Network::Proxy { port };
        let (code, output) = run_to_end(start(launch, &policy, support)?, Duration::from_secs(60))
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
            _ => {
                tracing::warn!(code, %output, "the sandbox's network test command failed");
                Err(format!("a test command failed (exit code {code})"))
            }
        }
    })();
    let _ = std::fs::remove_dir_all(&base);
    drop(other);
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

/// Starts `launch` in a BaseContainer confined to `policy`.
fn start(launch: Launch, policy: &SandboxPolicy, support: Support) -> Result<Contained, String> {
    if policy.network == Network::Unrestricted {
        return Err("this sandbox doesn't allow unrestricted network access".into());
    }
    let home = dirs::home_dir()
        .and_then(|h| std::fs::canonicalize(h).ok())
        .map(|h| plain(&h));
    let system: Vec<PathBuf> = SYSTEM_READ
        .iter()
        .filter_map(|name| launch.env.get(OsStr::new(name)))
        .map(PathBuf::from)
        .collect();
    let paths = Paths::plan(policy, &system, home.as_deref(), support, &RealDisk)?;
    let request = request(&launch, &paths, policy.network, &policy.local_ports)?;
    check(&request)?;
    let options = v1::SpawnOptions {
        telemetry: Some(v1::TelemetryConfig {
            enabled: Some(false),
        }),
    };
    let mut process = v1::spawn(request, options)
        .map_err(|e| format!("Windows couldn't start it in the sandbox ({e})"))?;
    for warning in process.warnings() {
        tracing::warn!(%warning, "command sandbox");
    }
    // No input can be sent: the command sees end-of-file, as with a null stdin.
    drop(process.take_stdin());
    Ok(Contained(process))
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

/// The request for `launch` under `paths`: no clipboard or input injection, exactly
/// `launch`'s environment, and no network but `network`'s proxy.
fn request(
    launch: &Launch,
    paths: &Paths,
    network: Network,
    local_ports: &[u16],
) -> Result<v1::ContainerRequest, String> {
    let mut request = v1::ContainerRequest::new(command_line(&launch.program, &launch.args)?);
    let mut config = v1::configs::ProcessContainerConfig::default();
    if !paths.enumerate.is_empty() {
        let mut filesystem = v1::configs::ProcessContainerFilesystem::default();
        filesystem.enumerate_paths = strings(&paths.enumerate)?;
        config.filesystem = Some(filesystem);
    }
    request.containment = v1::Containment::ProcessContainer(config);
    request.filesystem = Some(v1::FilesystemPolicy {
        readwrite_paths: strings(&paths.read_write)?,
        readonly_paths: strings(&paths.read)?,
        denied_paths: strings(&paths.deny)?,
        clear_policy_on_exit: None,
    });
    request.network = Some(network_policy(network, local_ports));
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

/// The egress allow rules for a proxied command: TCP to the proxy's port on `127.0.0.1`, and
/// to each of `local_ports` on `127.0.0.1` and `::1`.
fn proxy_rules(port: u16, local_ports: &[u16]) -> Vec<v1::NetworkRulePolicy> {
    let tcp = |port: u16| v1::NetworkPortPolicy {
        protocol: Some(v1::NetworkProtocol::Tcp),
        port: Some(port),
        end_port: None,
    };
    let mut rules = vec![v1::NetworkRulePolicy {
        to: Some(vec![v1::NetworkPeerPolicy::new("127.0.0.1/32")]),
        ports: Some(vec![tcp(port)]),
    }];
    if !local_ports.is_empty() {
        rules.push(v1::NetworkRulePolicy {
            to: Some(vec![
                v1::NetworkPeerPolicy::new("127.0.0.1/32"),
                v1::NetworkPeerPolicy::new("::1/128"),
            ]),
            ports: Some(local_ports.iter().map(|&p| tcp(p)).collect()),
        });
    }
    rules
}

/// No network; or, for a proxy, egress denied but for TCP to the proxy's port on
/// `127.0.0.1` (and the user's local ports), inbound denied, and host loopback opened for
/// those rules.
fn network_policy(network: Network, local_ports: &[u16]) -> v1::NetworkPolicy {
    let deny_egress = Some(v1::NetworkEgressPolicy {
        default: Some(v1::NetworkAction::Deny),
        ..Default::default()
    });
    match network {
        Network::Proxy { port } => v1::NetworkPolicy {
            egress: Some(v1::NetworkEgressPolicy {
                default: Some(v1::NetworkAction::Deny),
                allow: Some(proxy_rules(port, local_ports)),
                deny: None,
            }),
            ingress: Some(v1::NetworkIngressPolicy {
                default: Some(v1::NetworkAction::Deny),
                host_loopback: Some(v1::NetworkAction::Allow),
            }),
            runtime_config: None,
        },
        Network::Blocked | Network::Unrestricted => v1::NetworkPolicy {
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

/// A command running in its container. Dropping it kills the tree and tears the container
/// down.
struct Contained(v1::MxcProcess);

impl Started for Contained {
    fn take_output(&mut self) -> Vec<Box<dyn Read + Send>> {
        [self.0.take_stdout(), self.0.take_stderr()]
            .into_iter()
            .flatten()
            .collect()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        self.0.try_wait()
    }

    fn kill(&mut self) {
        // Terminates the container's job object and waits for it to empty; fails harmlessly
        // when nothing is left.
        let _ = self.0.kill();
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
            line(&["-NoProfile", "-EncodedCommand", "AAB+/=="]),
            r#""C:\Windows\System32\cmd.exe" -NoProfile -EncodedCommand AAB+/=="#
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
        let r = request(&launch, &plan, Network::Blocked, &[5432]).unwrap();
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
    fn a_proxied_request_may_reach_only_its_proxy_port() {
        let launch = Launch {
            program: r"C:\Windows\System32\cmd.exe".into(),
            args: vec![],
            cwd: r"C:\ws".into(),
            env: BTreeMap::new(),
        };
        let r = request(
            &launch,
            &Paths::default(),
            Network::Proxy { port: 4567 },
            &[],
        )
        .unwrap();
        let network = r.network.unwrap();
        let egress = network.egress.unwrap();
        assert_eq!(egress.default, Some(v1::NetworkAction::Deny));
        assert!(egress.deny.is_none());
        assert_eq!(
            egress.allow,
            Some(vec![v1::NetworkRulePolicy {
                to: Some(vec![v1::NetworkPeerPolicy::new("127.0.0.1/32")]),
                ports: Some(vec![v1::NetworkPortPolicy {
                    protocol: Some(v1::NetworkProtocol::Tcp),
                    port: Some(4567),
                    end_port: None,
                }]),
            }])
        );
        // Inbound denied: no `privateNetworkClientServer`, so no local network.
        let ingress = network.ingress.unwrap();
        assert_eq!(ingress.default, Some(v1::NetworkAction::Deny));
        assert_eq!(ingress.host_loopback, Some(v1::NetworkAction::Allow));
        // Not MXC's proxy mode, which would open every loopback port.
        assert!(network.runtime_config.is_none());
        let v1::Containment::ProcessContainer(config) = r.containment else {
            panic!("not a ProcessContainer");
        };
        assert!(config.network.is_none());
    }

    #[test]
    fn allowed_local_ports_are_opened_only_with_a_proxy() {
        let launch = Launch {
            program: r"C:\Windows\System32\cmd.exe".into(),
            args: vec![],
            cwd: r"C:\ws".into(),
            env: BTreeMap::new(),
        };
        let tcp = |port| v1::NetworkPortPolicy {
            protocol: Some(v1::NetworkProtocol::Tcp),
            port: Some(port),
            end_port: None,
        };
        let r = request(
            &launch,
            &Paths::default(),
            Network::Proxy { port: 4567 },
            &[5432, 6379],
        )
        .unwrap();
        let allow = r.network.unwrap().egress.unwrap().allow.unwrap();
        assert_eq!(allow.len(), 2);
        assert_eq!(
            allow[1],
            v1::NetworkRulePolicy {
                to: Some(vec![
                    v1::NetworkPeerPolicy::new("127.0.0.1/32"),
                    v1::NetworkPeerPolicy::new("::1/128"),
                ]),
                ports: Some(vec![tcp(5432), tcp(6379)]),
            }
        );
        // Without a proxy (network off), nothing.
        let r = request(&launch, &Paths::default(), Network::Blocked, &[5432]).unwrap();
        let network = r.network.unwrap();
        assert!(network.egress.unwrap().allow.is_none());
        assert_eq!(
            network.ingress.unwrap().host_loopback,
            Some(v1::NetworkAction::Deny)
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
            network: Network::Unrestricted,
            local_ports: Vec::new(),
        };
        let e = start(launch, &policy, BOTH).err().expect("refused");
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
    }

    impl Host {
        fn new() -> Self {
            let base = std::env::temp_dir().join(format!("opengent-mxc-{}", uuid::Uuid::new_v4()));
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
            let sandbox = Sandbox::with_backend(Arc::new(Mxc));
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
                timeout,
                max_output: 20_000,
                pause: None,
            };
            let ran = sandbox
                .run(launch, &self.policy(), false, limits, cancel)
                .await?;
            assert!(ran.enforced);
            // Tearing the container down closes every end of its output pipes.
            assert!(!ran.outcome.incomplete, "{}", ran.outcome.output);
            Ok((ran.outcome.exit, ran.outcome.output))
        }

        fn path(&self, rel: &str) -> String {
            plain(&self.base.join(rel)).display().to_string()
        }

        /// Runs `command` with a proxy on `port`.
        async fn run_proxied(&self, command: &str, port: u16) -> (Exit, String) {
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
            policy.network = Network::Proxy { port };
            let limits = Limits {
                timeout: MINUTE,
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
        assert!(Mxc.probe_network());
    }

    /// Through the proxy with curl.exe and PowerShell; around it, nothing on the internet.
    /// What else is reachable is printed: MXC's proxy mode opens all of loopback, and may
    /// open the local network (set `OPENGENT_TEST_LAN_ADDR=host:port` to a listening device
    /// on it to check).
    #[tokio::test]
    #[ignore = "needs Windows 11 24H2 or later"]
    async fn live_commands_reach_the_network_through_the_proxy() {
        use crate::sandbox::proxy::tests::{origin, FakeUpstream, TableGate};
        use crate::sandbox::proxy::Proxy;
        use std::net::{IpAddr, Ipv4Addr};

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
                    "(Invoke-WebRequest -UseBasicParsing http://allowed.test:{http}/ps).Content"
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
            let (_, out) = h
                .run_proxied(&connect(lan_host, lan_port.parse().unwrap()), port)
                .await;
            assert!(!out.contains("CONNECTED"), "{lan}: {out}");
        }
        let report = proxy.stop().await;
        let refused: Vec<String> = report.refused.iter().map(|(t, _)| t.to_string()).collect();
        assert_eq!(refused, ["denied.test:80"]);
    }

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
    }
}
