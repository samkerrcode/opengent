//! The way a proxied command reaches its proxy on Windows: a relay in an AppContainer of its
//! own, the command's only network peer.
//!
//! On this OS a BaseContainer's egress rules don't hold on loopback: once the host's
//! loopback is opened, every loopback port is reachable. So a proxied command gets MXC's
//! identity-scoped proxy instead (`allowedProxyPeer`): it may connect only to listeners of
//! one AppContainer profile, with the host's loopback, the local network and the internet
//! closed to its connections (not to connections from the local network: see the
//! module doc of `mxc`). The listener there is this relay, a PowerShell script (the one program every
//! AppContainer can read, so nothing is copied or has its permissions changed) that passes
//! each connection to the app over named pipes only it may open; the app's [`Bridge`] then
//! connects them to the command's proxy, unchanged from the other platforms.
//!
//! Each connection uses two pipes, one per direction, so that closing one direction (a
//! client's half-close, the proxy's end of a reply) reaches the other side as end-of-file,
//! as it would on TCP. The relay writes the same random 16-byte id at the start of both,
//! and the bridge pairs them by it. Pipe clients are accepted only from the relay's own
//! process: pipe names can be listed, and a command in another chat must not reach this
//! command's proxy.
//!
//! Every command has its own profile, so a command can't reach another command's relay.
//! The profile, its folder and the relay (in a kill-on-close job) end with the command;
//! profiles left behind by a process that died are deleted by the next one to start a relay.
//!
//! Starting a relay takes most of two seconds (a new profile, then PowerShell in it), so
//! once a command has started, the next one's is started in the background: a spare, never
//! used before and bound to no proxy (its bridge drops every connection) until a command
//! claims it. A spare nobody claims within [`SPARE_IDLE`] is discarded, as it is when the
//! process ends cleanly. The network check leaves none (a short command line run may never
//! use it); a host that expects commands asks for one (`Sandbox::warm_network`).

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use base64::Engine as _;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio_util::sync::CancellationToken;
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL, STILL_ACTIVE, WAIT_OBJECT_0};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, GetAppContainerFolderPath,
};
use windows::Win32::Security::{
    FreeSid, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, OpenProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    CREATE_NO_WINDOW, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTUPINFOEXW,
};

use super::super::peer;
use super::spare::Spare;

/// Profile names: this prefix, the owning process's id, and a random part. Lowercase, as
/// Windows names the profile's folder.
pub(super) const PREFIX: &str = "opengent.commandrelay.";
/// How long the relay has to start listening (PowerShell takes most of a second).
const READY_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a spare relay waits to be claimed before it's discarded.
const SPARE_IDLE: Duration = Duration::from_secs(5 * 60);
/// How long an ending process waits for a spare that is still being started, or already being
/// discarded, to be gone. Its profile is left for the next process to delete if that isn't
/// enough. Stopping a ready spare isn't bounded by this: it takes about 12 ms (measured on
/// Windows 11), and at worst the wait for its process in [`Relay`]'s drop.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// The error of a start that was given up.
const STOPPED: &str = "its network relay was stopped while starting";
/// How long a pipe client has to send its connection id.
const ID_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections waiting for their other pipe, and connections held at once; past these,
/// new ones are closed (the proxy itself holds at most 128).
const MAX_PENDING: usize = 64;
const MAX_OPEN: usize = 256;

/// The relay: listens on loopback in its AppContainer and passes each connection to the
/// app through the up and down pipes. `{READY}`, `{UP}` and `{DOWN}` are filled in.
const SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$listener.Start()
[IO.File]::WriteAllText('{READY}', "$($listener.LocalEndpoint.Port)`n")
function Open-Pipe($name, $id) {
  $p = [IO.Pipes.NamedPipeClientStream]::new('.', $name, [IO.Pipes.PipeDirection]::InOut, [IO.Pipes.PipeOptions]::Asynchronous)
  $p.Connect(10000)
  $p.Write($id, 0, $id.Length)
  $p
}
function Close-Connection($c) {
  foreach ($d in @($c.Up, $c.Down, $c.Client)) { if ($d) { try { $d.Dispose() } catch {} } }
}
$open = [Collections.ArrayList]::new()
$accept = $listener.AcceptTcpClientAsync()
while ($true) {
  try {
    if ($accept.Wait(20)) {
      $client = $accept.Result
      $accept = $listener.AcceptTcpClientAsync()
      $c = @{ Client = $client; Up = $null; Down = $null }
      try {
        $client.NoDelay = $true
        $id = [Guid]::NewGuid().ToByteArray()
        $c.Up = Open-Pipe '{UP}' $id
        $c.Down = Open-Pipe '{DOWN}' $id
        $stream = $client.GetStream()
        $c.Sent = $stream.CopyToAsync($c.Up)
        $c.Received = $c.Down.CopyToAsync($stream)
        [void]$open.Add($c)
      } catch { Close-Connection $c }
    }
  } catch { $accept = $listener.AcceptTcpClientAsync() }
  for ($i = $open.Count - 1; $i -ge 0; $i--) {
    $c = $open[$i]
    if ($c.Received.IsCompleted -or $c.Sent.IsFaulted) {
      Close-Connection $c
      $open.RemoveAt($i)
    } elseif ($c.Sent.IsCompleted -and $c.Up) {
      $c.Up.Dispose()
      $c.Up = $null
    }
  }
}"#;

/// A running relay for one command. Dropping it stops the relay and its bridge and deletes
/// the profile.
pub(super) struct Relay {
    /// The relay's loopback port, which the command's proxy variables name.
    port: u16,
    /// The AppContainer profile: the command's proxy peer.
    profile: String,
    /// Kill-on-close job holding the relay; closing it ends the relay.
    job: Option<OwnedHandle>,
    process: Option<OwnedHandle>,
    bridge: Option<Bridge>,
    /// Where the bridge connects: the command's proxy, or 0 while the relay is a spare.
    proxy_port: Arc<AtomicU16>,
}

/// The next command's relay, bound to no proxy.
static SPARE: Spare<Relay> = Spare::new(Relay::start_unless, SPARE_IDLE);
/// The proxy port and profile of every claim, so a live test can tell its own relays from
/// those of the tests running beside it in this process.
#[cfg(test)]
static CLAIMS: Mutex<Vec<(u16, String)>> = Mutex::new(Vec::new());
/// Live tests run beside each other in this process and share its one spare. A test that
/// claims a relay, or starts or discards the spare, holds this for reading; one that checks
/// what becomes of the spare, for writing. Taken once per test, never in a helper: a second
/// read waits for a waiting writer, which waits for the first.
#[cfg(test)]
pub(super) static SPARE_USE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

impl Relay {
    /// A relay for one command, passing connections to `127.0.0.1:proxy_port`: the spare if
    /// one is ready, else a new one (which blocks until it listens). Doesn't start the next
    /// spare: see [`warm_spare`].
    pub(super) fn claim(proxy_port: u16) -> Result<Self, String> {
        let relay = match SPARE.take() {
            Some(relay) if relay.running() => relay,
            // Dropped here: one that stopped is no use.
            _ => Self::start()?,
        };
        relay.proxy_port.store(proxy_port, Ordering::SeqCst);
        #[cfg(test)]
        CLAIMS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((proxy_port, relay.profile.clone()));
        Ok(relay)
    }

    /// Starts a relay bound to no proxy yet. Blocks until it listens.
    pub(super) fn start() -> Result<Self, String> {
        Self::start_unless(&|| false)
    }

    /// [`Relay::start`], given up (and cleaned up) soon after `stop` returns true.
    fn start_unless(stop: &dyn Fn() -> bool) -> Result<Self, String> {
        if stop() {
            return Err(STOPPED.into());
        }
        static PRUNED: Once = Once::new();
        PRUNED.call_once(prune_stale_profiles);

        let profile = format!(
            "{PREFIX}{}.{}",
            std::process::id(),
            &uuid::Uuid::new_v4().simple().to_string()[..16]
        );
        Self::start_as(profile, stop)
    }

    /// [`Relay::start_unless`] with a new profile named `profile`.
    fn start_as(profile: String, stop: &dyn Fn() -> bool) -> Result<Self, String> {
        let sid = Sid::create(&profile)?;
        // From here on, dropping `relay` deletes the profile.
        let mut relay = Relay {
            port: 0,
            profile,
            job: None,
            process: None,
            bridge: None,
            proxy_port: Arc::new(AtomicU16::new(0)),
        };
        let sid_string = sid.string()?;
        let folder = container_folder(&sid_string)?;
        let ready = folder.join("relay-port");
        let _ = std::fs::remove_file(&ready);

        let pipes = format!("opengent-relay-{}", uuid::Uuid::new_v4().simple());
        let (up, down) = (format!("{pipes}-up"), format!("{pipes}-down"));
        let relay_pid = Arc::new(AtomicU32::new(0));
        relay.bridge = Some(Bridge::start(
            &up,
            &down,
            &sid_string,
            relay_pid.clone(),
            relay.proxy_port.clone(),
        )?);

        let script = SCRIPT
            .replace("{READY}", &ready.display().to_string().replace('\'', "''"))
            .replace("{UP}", &up)
            .replace("{DOWN}", &down);
        let (job, process, pid) = spawn_in_container(&script, &sid)?;
        relay_pid.store(pid, Ordering::SeqCst);
        relay.job = Some(job);
        relay.process = Some(process);
        relay.port = wait_ready(&ready, relay.process.as_ref().expect("just set"), stop)?;
        Ok(relay)
    }

    pub(super) fn port(&self) -> u16 {
        self.port
    }

    pub(super) fn profile(&self) -> &str {
        &self.profile
    }

    /// Points the bridge at `127.0.0.1:proxy_port`.
    #[cfg(test)]
    pub(super) fn bind(&self, proxy_port: u16) {
        self.proxy_port.store(proxy_port, Ordering::SeqCst);
    }

    /// Whether the relay's PowerShell is still running.
    fn running(&self) -> bool {
        self.process.as_ref().is_some_and(|p| unsafe {
            WaitForSingleObject(HANDLE(p.as_raw_handle()), 0) != WAIT_OBJECT_0
        })
    }
}

/// Starts a spare relay in the background, unless one is ready or being started. It is
/// discarded after [`SPARE_IDLE`] if no command has claimed it.
pub(super) fn warm_spare() {
    SPARE.warm();
}

/// Stops the spare relay, or one being started, and starts no more: the process is ending.
pub(super) fn close_spare() {
    SPARE.close(CLOSE_TIMEOUT);
}

/// The profiles of the relays claimed for the proxy on `proxy_port`. Ask while that proxy
/// still holds the port: another could get it afterwards.
#[cfg(test)]
pub(super) fn claimed_for(proxy_port: u16) -> Vec<String> {
    CLAIMS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(port, _)| *port == proxy_port)
        .map(|(_, profile)| profile.clone())
        .collect()
}

/// Stops the spare relay, waiting first for one being started (up to [`READY_TIMEOUT`]).
/// Returns its profile's name, if there was one.
#[cfg(test)]
pub(super) fn discard_spare() -> Option<String> {
    // Dropped here, after its name is copied.
    SPARE
        .discard(READY_TIMEOUT)
        .map(|relay| relay.profile.clone())
}

/// The profile of the spare relay, if one is ready.
#[cfg(test)]
pub(super) fn spare_profile() -> Option<String> {
    SPARE.peek(|relay| relay.profile.clone())
}

impl Drop for Relay {
    fn drop(&mut self) {
        drop(self.bridge.take());
        // Closing the kill-on-close job ends the relay; its profile is deleted once it has.
        drop(self.job.take());
        if let Some(process) = self.process.take() {
            unsafe {
                let _ = WaitForSingleObject(HANDLE(process.as_raw_handle()), 5_000);
            }
        }
        unsafe {
            if let Err(e) = DeleteAppContainerProfile(&HSTRING::from(self.profile.as_str())) {
                tracing::warn!(error = %e, "a command relay's profile couldn't be deleted");
            }
        }
    }
}

/// Waits for the relay to write its port to `ready`, to exit, or for `stop`.
fn wait_ready(ready: &Path, process: &OwnedHandle, stop: &dyn Fn() -> bool) -> Result<u16, String> {
    let started = Instant::now();
    loop {
        // The port and a newline, written at once: anything else is a write in progress.
        if let Ok(text) = std::fs::read_to_string(ready) {
            if let Some(port) = text.strip_suffix('\n').and_then(|p| p.parse::<u16>().ok()) {
                return Ok(port);
            }
        }
        if unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), 0) } == WAIT_OBJECT_0 {
            return Err("its network relay stopped while starting".into());
        }
        if stop() {
            return Err(STOPPED.into());
        }
        if started.elapsed() > READY_TIMEOUT {
            return Err("its network relay didn't start".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An AppContainer profile's SID, freed on drop.
struct Sid(PSID);

impl Sid {
    fn create(profile: &str) -> Result<Self, String> {
        let name = HSTRING::from(profile);
        unsafe { CreateAppContainerProfile(&name, &name, &name, None) }
            .map(Self)
            .map_err(|e| format!("its network relay's profile couldn't be made ({e})"))
    }

    fn string(&self) -> Result<String, String> {
        unsafe {
            let mut s = PWSTR::null();
            ConvertSidToStringSidW(self.0, &mut s)
                .map_err(|e| format!("its network relay's profile has no SID ({e})"))?;
            let out = s.to_string();
            let _ = LocalFree(Some(HLOCAL(s.0.cast())));
            out.map_err(|e| e.to_string())
        }
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        unsafe {
            FreeSid(self.0);
        }
    }
}

/// The profile's own folder, which its processes may write.
fn container_folder(sid: &str) -> Result<PathBuf, String> {
    unsafe {
        let path = GetAppContainerFolderPath(&HSTRING::from(sid))
            .map_err(|e| format!("its network relay's folder wasn't found ({e})"))?;
        let out = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        out.map(PathBuf::from).map_err(|e| e.to_string())
    }
}

/// Starts PowerShell running `script` in the AppContainer `sid` (no capabilities), in a
/// kill-on-close job; returns the job, the process and its id. Windows creates it in the job
/// (`PROC_THREAD_ATTRIBUTE_JOB_LIST`): put there afterwards, a relay whose app was killed in
/// between would stay, suspended, for good (#146).
fn spawn_in_container(script: &str, sid: &Sid) -> Result<(OwnedHandle, OwnedHandle, u32), String> {
    let fail = |e: windows::core::Error| format!("its network relay couldn't start ({e})");
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let powershell = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let encoded: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut command_line: Vec<u16> = format!(
        "\"{}\" -NoProfile -NonInteractive -NoLogo -ExecutionPolicy Bypass -EncodedCommand {}",
        powershell.display(),
        base64::engine::general_purpose::STANDARD.encode(encoded)
    )
    .encode_utf16()
    .chain(Some(0))
    .collect();
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).map_err(fail)?;
        let job = OwnedHandle::from_raw_handle(job.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(fail)?;

        let mut capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: sid.0,
            ..Default::default()
        };
        let jobs = [HANDLE(job.as_raw_handle())];
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 2, None, &mut size);
        let mut buffer = vec![0u8; size];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(list), 2, None, &mut size).map_err(fail)?;
        let started = (|| {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                Some((&raw mut capabilities).cast()),
                size_of::<SECURITY_CAPABILITIES>(),
                None,
                None,
            )?;
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                Some(jobs.as_ptr().cast()),
                size_of_val(&jobs),
                None,
                None,
            )?;
            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.lpAttributeList = list;
            let mut info = PROCESS_INFORMATION::default();
            CreateProcessW(
                PCWSTR::null(),
                Some(PWSTR(command_line.as_mut_ptr())),
                None,
                None,
                false,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                None,
                PCWSTR::null(),
                &startup.StartupInfo,
                &mut info,
            )?;
            Ok::<_, windows::core::Error>(info)
        })();
        DeleteProcThreadAttributeList(list);
        let info = started.map_err(fail)?;
        let process = OwnedHandle::from_raw_handle(info.hProcess.0);
        drop(OwnedHandle::from_raw_handle(info.hThread.0));
        Ok((job, process, info.dwProcessId))
    }
}

/// Deletes the relay profiles of processes that are no longer running (left behind by a
/// crash). Profiles of running processes, this one's included, are theirs.
pub(super) fn prune_stale_profiles() {
    let Some(packages) = dirs::data_local_dir().map(|d| d.join("Packages")) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(packages) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name
            .strip_prefix(PREFIX)
            .and_then(|rest| rest.split('.').next())
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == std::process::id() || running(pid) {
            continue;
        }
        if let Err(e) = unsafe { DeleteAppContainerProfile(&HSTRING::from(name.as_str())) } {
            tracing::debug!(error = %e, profile = %name, "a stale relay profile couldn't be deleted");
        }
    }
}

pub(super) fn running(pid: u32) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let handle = OwnedHandle::from_raw_handle(handle.0);
        let mut code = 0u32;
        GetExitCodeProcess(HANDLE(handle.as_raw_handle()), &mut code).is_ok()
            && code == STILL_ACTIVE.0 as u32
    }
}

/// The app's end of the relay: two pipe servers, and a thread that pairs their connections
/// and joins each pair to the proxy. Dropping it closes every connection.
struct Bridge {
    stop: CancellationToken,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// A security descriptor from SDDL, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

// Never written after it's made: only read, by pipe creation on the bridge's thread.
unsafe impl Send for Descriptor {}
unsafe impl Sync for Descriptor {}

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

/// Which pipe a connection came in on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// From the command to the proxy.
    Up,
    /// From the proxy to the command.
    Down,
}

/// Connections with one pipe so far, by id.
type Pending = Arc<Mutex<HashMap<[u8; 16], (Direction, NamedPipeServer)>>>;

impl Bridge {
    /// Creates both pipes (only the relay's AppContainer may open them, besides this
    /// account and the system), then serves them on a thread of its own.
    fn start(
        up: &str,
        down: &str,
        container_sid: &str,
        relay_pid: Arc<AtomicU32>,
        proxy_port: Arc<AtomicU16>,
    ) -> Result<Self, String> {
        let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;OW)(A;;GRGW;;;{container_sid})S:(ML;;NW;;;LW)");
        let descriptor = unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .map_err(|e| format!("its network relay's pipes couldn't be secured ({e})"))?;
            Descriptor(sd)
        };
        let names = [
            (Direction::Up, format!(r"\\.\pipe\{up}")),
            (Direction::Down, format!(r"\\.\pipe\{down}")),
        ];
        let stop = CancellationToken::new();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let token = stop.clone();
        let thread = std::thread::Builder::new()
            .name("command-relay-bridge".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let descriptor = descriptor;
                    let mut first = Vec::new();
                    for (direction, name) in &names {
                        match create_pipe(name, &descriptor, true) {
                            Ok(server) => first.push((*direction, name.clone(), server)),
                            Err(e) => {
                                let _ = ready_tx.send(Err(e.to_string()));
                                return;
                            }
                        }
                    }
                    let _ = ready_tx.send(Ok(()));
                    let pending: Pending = Arc::default();
                    let open = Arc::new(tokio::sync::Semaphore::new(MAX_OPEN));
                    let descriptor = Arc::new(descriptor);
                    for (direction, name, server) in first {
                        tokio::spawn(accept(
                            direction,
                            name,
                            server,
                            descriptor.clone(),
                            relay_pid.clone(),
                            pending.clone(),
                            open.clone(),
                            proxy_port.clone(),
                        ));
                    }
                    token.cancelled().await;
                });
                // Dropping the runtime drops every connection.
            })
            .map_err(|e| format!("its network relay couldn't start ({e})"))?;
        let bridge = Self {
            stop,
            thread: Some(thread),
        };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(bridge),
            Ok(Err(e)) => Err(format!("its network relay's pipes couldn't be made ({e})")),
            Err(_) => Err("its network relay's pipes couldn't be made".into()),
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn create_pipe(
    name: &str,
    descriptor: &Descriptor,
    first: bool,
) -> std::io::Result<NamedPipeServer> {
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0 .0,
        bInheritHandle: false.into(),
    };
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true);
    // SAFETY: `attributes` and the descriptor it points to outlive the call.
    unsafe {
        options.create_with_security_attributes_raw(name, (&raw mut attributes).cast::<c_void>())
    }
}

/// Accepts connections on one pipe for as long as the bridge runs, each in a fresh
/// instance.
#[allow(clippy::too_many_arguments)]
async fn accept(
    direction: Direction,
    name: String,
    mut server: NamedPipeServer,
    descriptor: Arc<Descriptor>,
    relay_pid: Arc<AtomicU32>,
    pending: Pending,
    open: Arc<tokio::sync::Semaphore>,
    proxy_port: Arc<AtomicU16>,
) {
    loop {
        if server.connect().await.is_err() {
            // A client that came and went: this instance can't be used again.
            match create_pipe(&name, &descriptor, false) {
                Ok(next) => server = next,
                Err(_) => return,
            }
            continue;
        }
        let connected = server;
        server = match create_pipe(&name, &descriptor, false) {
            Ok(next) => next,
            Err(_) => return,
        };
        tokio::spawn(admit(
            direction,
            connected,
            relay_pid.clone(),
            pending.clone(),
            open.clone(),
            proxy_port.clone(),
        ));
    }
}

/// Checks that a pipe client is the relay and reads its connection id; once both pipes of
/// a connection are here, joins them to the proxy.
async fn admit(
    direction: Direction,
    mut pipe: NamedPipeServer,
    relay_pid: Arc<AtomicU32>,
    pending: Pending,
    open: Arc<tokio::sync::Semaphore>,
    proxy_port: Arc<AtomicU16>,
) {
    let mut client = 0u32;
    let ok =
        unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut client).is_ok() };
    if !ok || client == 0 || client != relay_pid.load(Ordering::SeqCst) {
        return;
    }
    let mut id = [0u8; 16];
    match tokio::time::timeout(ID_TIMEOUT, pipe.read_exact(&mut id)).await {
        Ok(Ok(_)) => {}
        _ => return,
    }
    let pair = {
        let mut pending = pending.lock().expect("relay pending lock");
        match pending.remove(&id) {
            Some((other, partner)) if other != direction => Some(match direction {
                Direction::Up => (pipe, partner),
                Direction::Down => (partner, pipe),
            }),
            // The same id twice on one pipe: not the relay's doing; drop both.
            Some(_) => None,
            None => {
                if pending.len() < MAX_PENDING {
                    pending.insert(id, (direction, pipe));
                }
                None
            }
        }
    };
    let Some((up, down)) = pair else {
        return;
    };
    let Ok(permit) = open.try_acquire_owned() else {
        return;
    };
    let _permit = permit;
    // A spare relay isn't any command's yet: it has no proxy.
    let proxy_port = proxy_port.load(Ordering::SeqCst);
    if proxy_port == 0 {
        return;
    }
    join(up, down, proxy_port).await;
}

/// Joins one connection's pipes to the proxy until both directions have ended.
async fn join(mut up: NamedPipeServer, mut down: NamedPipeServer, proxy_port: u16) {
    // The proxy takes connections only from here: `_registered` is how it knows them. Dropped
    // before `proxy`, whose port another program could get once it is closed.
    let Ok((mut proxy, _registered)) = peer::connect(proxy_port).await else {
        return;
    };
    let _ = proxy.set_nodelay(true);
    let (mut from_proxy, mut to_proxy) = proxy.split();
    // The command's end-of-file reaches the proxy as a half-close.
    let sent = async move {
        let _ = tokio::io::copy(&mut up, &mut to_proxy).await;
        let _ = to_proxy.shutdown().await;
    };
    // The proxy's reaches the relay as the down pipe closing (dropped with this block),
    // after which the relay closes the command's connection.
    let received = async move {
        let _ = tokio::io::copy(&mut from_proxy, &mut down).await;
        let _ = down.flush().await;
    };
    tokio::join!(sent, received);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exists(profile: &str) -> bool {
        dirs::data_local_dir()
            .unwrap()
            .join("Packages")
            .join(profile)
            .exists()
    }

    /// A relay told to stop while it starts does, and leaves no profile.
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_a_stopped_start_leaves_no_profile() {
        // A name of its own: other tests' relays come and go in this process.
        let profile = format!("{PREFIX}{}.stopped", std::process::id());
        // First asked once PowerShell is starting.
        let started = Relay::start_as(profile.clone(), &|| {
            assert!(exists(&profile), "stopped before it had a profile");
            true
        });
        assert_eq!(started.err().as_deref(), Some(STOPPED));
        assert!(!exists(&profile), "the profile is still there");
    }

    /// A profile whose process is gone is deleted; this process's own are kept.
    #[test]
    #[ignore = "needs Windows 11 24H2 or later"]
    fn live_stale_profiles_are_deleted() {
        // Process ids are multiples of 4: no process has this one.
        let stale = format!("{PREFIX}4294967295.test");
        let own = format!("{PREFIX}{}.test", std::process::id());
        let sids = [Sid::create(&stale).unwrap(), Sid::create(&own).unwrap()];
        assert!(exists(&stale) && exists(&own));
        prune_stale_profiles();
        assert!(!exists(&stale), "the stale profile is still there");
        assert!(exists(&own), "this process's profile was deleted");
        drop(sids);
        unsafe { DeleteAppContainerProfile(&HSTRING::from(own.as_str())).unwrap() };
    }
}
