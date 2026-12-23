//! The process runner: starts a [`Launch`] as its own process tree (a process group on
//! Unix, a job object on Windows), or takes over a tree a backend started ([`Started`]),
//! waits for it within a timeout, and captures stdout and stderr merged into one bounded
//! head + tail buffer. The timeout, cancellation and the end of the command each kill the
//! whole tree, so nothing the command started in the background outlives it.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io::Read;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use process_wrap::tokio::{ChildWrapper, CommandWrap};
use tokio_util::sync::CancellationToken;

use super::output::Readers;
use super::{Confined, Launch, Started};

/// How long a command may run and how much of its output is kept.
#[derive(Debug, Clone)]
pub struct Limits {
    pub timeout: Duration,
    /// Bytes of output kept: the first ~40% and the last ~60%; the middle is dropped.
    pub max_output: usize,
    /// Time that doesn't count toward `timeout` (the command waits on the user).
    pub pause: Option<Arc<Pause>>,
}

/// While anything holds it, a command's timeout stands still: the network proxy holds it
/// while the user decides whether the command may reach a domain, so a slow answer doesn't
/// time the command out.
#[derive(Debug, Default)]
pub struct Pause(Mutex<PauseState>);

#[derive(Debug, Default)]
struct PauseState {
    holders: usize,
    since: Option<Instant>,
    total: Duration,
}

impl Pause {
    /// Pauses the clock until the guard is dropped (holds nest).
    pub fn hold(self: &Arc<Self>) -> PauseGuard {
        let mut s = self.0.lock().expect("pause lock");
        if s.holders == 0 {
            s.since = Some(Instant::now());
        }
        s.holders += 1;
        PauseGuard(self.clone())
    }

    /// Time paused so far, and whether the clock is paused now.
    pub(crate) fn paused(&self) -> (Duration, bool) {
        let s = self.0.lock().expect("pause lock");
        let current = s.since.map_or(Duration::ZERO, |t| t.elapsed());
        (s.total + current, s.holders > 0)
    }
}

/// Keeps a [`Pause`] held.
pub struct PauseGuard(Arc<Pause>);

impl Drop for PauseGuard {
    fn drop(&mut self) {
        let mut s = self.0 .0.lock().expect("pause lock");
        s.holders -= 1;
        if s.holders == 0 {
            if let Some(since) = s.since.take() {
                s.total += since.elapsed();
            }
        }
    }
}

/// How often a paused clock is looked at again.
const PAUSED_POLL: Duration = Duration::from_millis(200);

/// Resolves once `limits.timeout` has passed since `started`, not counting paused time.
async fn expired(started: Instant, limits: &Limits) {
    let Some(pause) = &limits.pause else {
        return tokio::time::sleep_until((started + limits.timeout).into()).await;
    };
    loop {
        let (paused, now) = pause.paused();
        if now {
            tokio::time::sleep(PAUSED_POLL).await;
            continue;
        }
        let deadline = started + limits.timeout + paused;
        if Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep_until(deadline.into()).await;
    }
}

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    /// Killed by a signal (Unix).
    Signal(i32),
    /// Still running at the timeout; its tree was killed.
    TimedOut,
}

#[derive(Debug, Clone)]
pub struct CommandOutcome {
    pub exit: Exit,
    /// stdout and stderr merged in the order they arrived, lossily decoded as UTF-8. When
    /// output was dropped, a marker between the head and the tail says how much.
    pub output: String,
    /// Bytes dropped from the middle.
    pub omitted: u64,
    /// A process outside the tree (one that detached itself) still held the output open
    /// when the command ended, so later output is missing.
    pub incomplete: bool,
    pub elapsed: Duration,
    /// What the sandbox found or undid once the command's processes were gone
    /// ([`Started::finish`]), worded for the model.
    pub notes: Vec<String>,
}

/// The directories a shell launch points at: where it runs, and the `HOME` and temporary
/// directory it is given.
#[derive(Debug, Clone)]
pub struct ShellDirs {
    pub cwd: PathBuf,
    pub home: PathBuf,
    pub tmp: PathBuf,
}

/// Variables passed through from the app's environment when set: what the shell and the
/// OS need to find programs and work at all. Everything else is dropped.
#[cfg(unix)]
const PASS_THROUGH: &[&str] = &["PATH", "LANG"];
#[cfg(windows)]
const PASS_THROUGH: &[&str] = &[
    "PATH",
    "LANG",
    "PATHEXT",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    // Where programs and shared data are installed; many tools look these up.
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "ProgramData",
    "ALLUSERSPROFILE",
];

/// Lines PowerShell runs before the command: no progress records on the error stream, the
/// two modules nearly every command uses, UTF-8 both ways through the pipe, and the
/// command's proxy (if it has one) for .NET's web requests (`Invoke-WebRequest` and the
/// like), which don't read `HTTPS_PROXY` in Windows PowerShell.
///
/// The modules are imported by name because auto-loading them makes Windows PowerShell
/// analyse every module on `PSModulePath` ahead of them, `Program Files` first. With large
/// ones installed there (the Az modules, on GitHub's Windows runners) that took ~17 s on
/// every launch, with a fresh home or a reused one. Imported, a command's first cmdlet ran
/// in under 0.5 s there, start-up included (#164).
/// `-ErrorAction Ignore`: if an import fails, auto-loading still applies.
#[cfg(windows)]
const PS_PRELUDE: &str = "$ProgressPreference = 'SilentlyContinue'\n\
    Import-Module Microsoft.PowerShell.Utility, Microsoft.PowerShell.Management -ErrorAction Ignore\n\
    [Console]::OutputEncoding = [Text.Encoding]::UTF8\n\
    $OutputEncoding = [Text.Encoding]::UTF8\n\
    if ($env:HTTPS_PROXY) { [Net.WebRequest]::DefaultWebProxy = [Net.WebProxy]::new($env:HTTPS_PROXY) }\n";
/// Exit with the failing native program's code (or 1) when the last statement failed, as
/// `bash -c` would.
#[cfg(windows)]
const PS_EPILOGUE: &str =
    "\n$__ok = $?\nif (-not $__ok) { if ($LASTEXITCODE) { exit $LASTEXITCODE } else { exit 1 } }\n";

/// A shell command as a launch: `/bin/bash -c` on Unix, `powershell -NoProfile
/// -NonInteractive -ExecutionPolicy Bypass -Command` on Windows. The environment is the small allowlist
/// above, taken from `inherited`, plus `HOME` (and on Windows the profile folders) and the
/// temporary directory pointing at `dirs`.
pub fn shell_launch(
    command: &str,
    dirs: &ShellDirs,
    inherited: impl Fn(&str) -> Option<OsString>,
) -> Launch {
    let mut env = BTreeMap::new();
    for name in PASS_THROUGH {
        if let Some(v) = inherited(name) {
            env.insert(OsString::from(name), v);
        }
    }
    #[cfg(unix)]
    {
        env.entry("PATH".into())
            .or_insert_with(|| "/usr/bin:/bin:/usr/sbin:/sbin".into());
        env.entry("LANG".into())
            .or_insert_with(|| "en_US.UTF-8".into());
        env.insert("HOME".into(), dirs.home.clone().into_os_string());
        env.insert("TMPDIR".into(), dirs.tmp.clone().into_os_string());
        Launch {
            program: "/bin/bash".into(),
            args: vec!["-c".into(), command.into()],
            cwd: dirs.cwd.clone(),
            env,
        }
    }
    #[cfg(windows)]
    {
        let system_root = env
            .get(std::ffi::OsStr::new("SystemRoot"))
            .cloned()
            .unwrap_or_else(|| r"C:\Windows".into());
        // Without `PSModulePath`, Windows PowerShell 5.1 spends ~22 s working out a default
        // on every launch (measured on CI). It is set rather than inherited: an app started
        // from PowerShell 7 inherits one that breaks 5.1's module loading.
        let program_files = env
            .get(std::ffi::OsStr::new("ProgramFiles"))
            .cloned()
            .unwrap_or_else(|| r"C:\Program Files".into());
        env.insert(
            "PSModulePath".into(),
            ps_module_path(Path::new(&program_files), Path::new(&system_root)),
        );
        let (cwd, home, tmp) = (plain(&dirs.cwd), plain(&dirs.home), plain(&dirs.tmp));
        for name in ["HOME", "USERPROFILE"] {
            env.insert(name.into(), home.clone().into_os_string());
        }
        env.insert("APPDATA".into(), home.join(r"AppData\Roaming").into());
        env.insert("LOCALAPPDATA".into(), home.join(r"AppData\Local").into());
        for name in ["TEMP", "TMP"] {
            env.insert(name.into(), tmp.clone().into_os_string());
        }
        let restore = ps_restore_dirs(&env);
        let bootstrap = ps_bootstrap(&format!("{restore}{PS_PRELUDE}{command}{PS_EPILOGUE}"));
        Launch {
            program: PathBuf::from(system_root)
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            args: vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                // For this process only: script shims such as `npm.ps1` run whatever the
                // machine's policy (Windows' default refuses them, and so does the sandbox's
                // view of it). The policy is a convenience switch, not a security boundary.
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-Command".into(),
                bootstrap.into(),
            ],
            cwd,
            env,
        }
    }
}

/// For tests that don't test the shell itself: [`shell_launch`]'s environment and directories,
/// but on Windows `cmd.exe /d /s /c` instead of Windows PowerShell, which can take seconds to
/// start on a busy CI runner where `cmd.exe` takes milliseconds (#164). Unix keeps `bash -c`.
///
/// `script` is a `cmd.exe` command line on Windows. It must not contain `"`: Rust quotes the
/// argument for the C runtime's rules, and `/s` then strips only that outer pair.
#[cfg(test)]
pub(super) fn quick_launch(script: &str, dirs: &ShellDirs) -> Launch {
    #[cfg_attr(unix, allow(unused_mut))]
    let mut launch = shell_launch(script, dirs, |name| std::env::var_os(name));
    #[cfg(windows)]
    {
        assert!(
            !script.contains('"'),
            "a quote in a cmd test script: {script}"
        );
        let system_root = launch
            .env
            .get(std::ffi::OsStr::new("SystemRoot"))
            .cloned()
            .unwrap_or_else(|| r"C:\Windows".into());
        launch.program = PathBuf::from(system_root).join(r"System32\cmd.exe");
        launch.args = vec!["/d".into(), "/s".into(), "/c".into(), script.into()];
    }
    launch
}

/// The `-Command` text that runs `script` in Windows PowerShell: the script travels as UTF-8
/// base64 inside a fixed bootstrap that decodes it and dot-sources it (same scope, and `exit`
/// still ends the process). Not `-EncodedCommand`: with it, Windows PowerShell writes the
/// error, warning and information streams to a redirected stderr as CLIXML (#143).
///
/// The result never contains `"` or `\` (base64's alphabet can't end the single-quoted
/// string, and the fixed text has neither), so both Rust's and mxc's command-line quoting
/// pass it through as one argument with nothing escaped. Compiled for tests on every
/// platform so that stays checked off Windows too.
#[cfg(any(windows, test))]
pub(super) fn ps_bootstrap(script: &str) -> String {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(script);
    format!(
        ". ([scriptblock]::Create([Text.Encoding]::UTF8.GetString(\
         [Convert]::FromBase64String('{encoded}'))))"
    )
}

/// Lines that set `TEMP`, `TMP` and `LOCALAPPDATA` back to their values in `env`. Starting a BaseContainer
/// (the Windows sandbox) points them at a folder of the container's own in
/// `LOCALAPPDATA\Packages`, a new one for every command and removed after it (#217), so
/// without these the command's temporary files and tools' caches would go there and not to
/// the workspace's `.tmp` and `.home`. Its child processes inherit the shell's values. A
/// value that isn't valid Unicode is left alone (the sandbox refuses such an environment).
#[cfg(windows)]
fn ps_restore_dirs(env: &BTreeMap<OsString, OsString>) -> String {
    let mut lines = String::new();
    for name in ["TEMP", "TMP", "LOCALAPPDATA"] {
        if let Some(value) = env.get(std::ffi::OsStr::new(name)).and_then(|v| v.to_str()) {
            lines.push_str(&format!("$env:{name} = {}\n", ps_literal(value)));
        }
    }
    lines
}

/// `s` as a PowerShell single-quoted string. PowerShell also ends one at the typographic
/// single quotes, so each of them is doubled too.
#[cfg(windows)]
fn ps_literal(s: &str) -> String {
    let mut quoted = String::with_capacity(s.len() + 2);
    quoted.push('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

/// Windows PowerShell's system module folders, as its own default lists them.
#[cfg(windows)]
fn ps_module_path(program_files: &Path, system_root: &Path) -> OsString {
    let mut v = program_files
        .join(r"WindowsPowerShell\Modules")
        .into_os_string();
    v.push(";");
    v.push(system_root.join(r"system32\WindowsPowerShell\v1.0\Modules"));
    v
}

/// A canonical Windows path without its verbatim prefix (`\\?\C:\x` → `C:\x`, `\\?\UNC\s\x`
/// → `\\s\x`): `cmd.exe` refuses a verbatim working directory, and many programs mishandle
/// one in `HOME` or `TEMP`.
#[cfg(windows)]
pub(crate) fn plain(path: &std::path::Path) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// How often a backend-started tree is polled for its exit.
const POLL: Duration = Duration::from_millis(20);

/// The running tree. Dropping it kills every process in it.
enum Tree {
    /// Started here, as a process group / job object.
    Own(Box<dyn ChildWrapper>),
    /// Started by the sandbox backend, which owns the tree.
    Backend(Box<dyn Started>),
}

impl Tree {
    /// Waits for the command's own process to exit. For a tree started here, the tree
    /// wrapper (process group / job object) adds the only layer over that process; its own
    /// `wait` would also wait for everything left in the background.
    async fn wait(&mut self) -> std::io::Result<Exit> {
        match self {
            Tree::Own(child) => child.inner_mut().wait().await.map(exit_of),
            Tree::Backend(process) => loop {
                if let Some(code) = process.try_wait()? {
                    return Ok(Exit::Code(code));
                }
                tokio::time::sleep(POLL).await;
            },
        }
    }

    /// Kills every process left in the tree and lets it go. After a timeout, gives the
    /// command's own process a moment to be reaped. A backend's notes on what it found once
    /// the tree was gone ([`Started::finish`]).
    async fn end(self, timed_out: bool) -> Vec<String> {
        match self {
            Tree::Own(mut child) => {
                // Fails harmlessly when nothing is left to kill.
                let _ = child.start_kill();
                if timed_out {
                    let _ = tokio::time::timeout(Duration::from_secs(2), child.inner_mut().wait())
                        .await;
                }
                Vec::new()
            }
            // A backend's kill waits for the tree to be gone and its drop tears the
            // container down: both block, as may `finish`.
            Tree::Backend(mut process) => tokio::task::spawn_blocking(move || {
                process.kill();
                let notes = process.finish();
                drop(process);
                notes
            })
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "command: the sandbox's after-command check stopped");
                vec![
                    "The sandbox's check after this command stopped unexpectedly, so anything \
                      it would have reported is missing; the app's log may say more."
                        .into(),
                ]
            }),
        }
    }
}

fn spawn(launch: &Launch, output: std::io::PipeWriter) -> std::io::Result<Tree> {
    let mut cmd = tokio::process::Command::new(&launch.program);
    cmd.args(&launch.args)
        .current_dir(&launch.cwd)
        .env_clear()
        .envs(&launch.env)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output);
    let mut cmd = CommandWrap::from(cmd);
    #[cfg(unix)]
    cmd.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    {
        // A GUI app's console child would otherwise open a window for every command.
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.wrap(process_wrap::tokio::CreationFlags(CREATE_NO_WINDOW));
        cmd.wrap(process_wrap::tokio::JobObject);
    }
    // Kills the tree when it's dropped; with the job object's kill-on-close, the tree also
    // dies if the app does.
    cmd.wrap(process_wrap::tokio::KillOnDrop);
    let child = cmd.spawn()?;
    // `cmd` (and with it this process's copies of the pipe's write end) is dropped here, so
    // the reader sees end-of-file once every process in the tree has exited.
    Ok(Tree::Own(child))
}

/// How a run ended before the tree is stopped.
enum Ended {
    Exit(Exit),
    Cancelled,
    Failed(std::io::Error),
}

/// Runs a confined command to completion, timeout or cancellation. `Err` texts are tool
/// errors: the command couldn't start, or the call was cancelled (the tree is killed either
/// way).
pub(super) async fn run(
    confined: Confined,
    limits: Limits,
    cancel: &CancellationToken,
) -> Result<CommandOutcome, String> {
    let started = Instant::now();
    let (mut tree, outputs) = match confined {
        Confined::Launch(launch) => {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let (reader, writer) =
                std::io::pipe().map_err(|e| format!("the command couldn't be started ({e})"))?;
            let tree = spawn(&launch, writer).map_err(|e| {
                format!(
                    "the command couldn't be started (`{}`: {e})",
                    launch.program.display()
                )
            })?;
            #[cfg(unix)]
            let output = reader.into();
            #[cfg(windows)]
            let output: super::Output = Box::new(reader);
            (tree, vec![output])
        }
        Confined::Started(mut process) => {
            let outputs = process.take_output();
            (Tree::Backend(process), outputs)
        }
    };
    if cancel.is_cancelled() {
        let notes = tree.end(false).await;
        return Err(with_notes("cancelled".into(), &notes));
    }
    let capture = Arc::new(Mutex::new(Capture::new(limits.max_output)));
    let kept = capture.clone();
    let readers = Readers::spawn(outputs, move |output| {
        let mut first = true;
        read_chars(output, |bytes| {
            if std::mem::take(&mut first) {
                tracing::debug!(ms = started.elapsed().as_millis(), "command: first output");
            }
            kept.lock().expect("capture lock").push(bytes)
        });
    });
    // Dropped on every way out, which ends the threads even if a stream is still open.
    let mut readers = match readers {
        Ok(readers) => readers,
        Err(e) => {
            let notes = tree.end(false).await;
            return Err(with_notes(
                format!("the command couldn't be started ({e})"),
                &notes,
            ));
        }
    };

    let ended = tokio::select! {
        biased;
        _ = cancel.cancelled() => Ended::Cancelled,
        status = tree.wait() => match status {
            Ok(exit) => Ended::Exit(exit),
            Err(e) => Ended::Failed(e),
        },
        _ = expired(started, &limits) => Ended::Exit(Exit::TimedOut),
    };
    tracing::debug!(ms = started.elapsed().as_millis(), "command: exited");
    // Stop whatever is left: everything on a timeout or cancellation, background processes
    // otherwise.
    let notes = tree.end(matches!(ended, Ended::Exit(Exit::TimedOut))).await;
    tracing::debug!(ms = started.elapsed().as_millis(), "command: ended");
    let exit = match ended {
        Ended::Exit(exit) => exit,
        Ended::Cancelled => return Err(with_notes("cancelled".into(), &notes)),
        Ended::Failed(e) => {
            return Err(with_notes(
                format!("the command's status couldn't be read ({e})"),
                &notes,
            ))
        }
    };
    // The pipes close once the tree is gone; a process that left the tree may keep one open.
    let incomplete = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(with_notes("cancelled".into(), &notes)),
        r = tokio::time::timeout(Duration::from_secs(2), readers.ended()) => r.is_err(),
    };
    drop(readers);
    let (output, omitted) = capture.lock().expect("capture lock").text();
    Ok(CommandOutcome {
        exit,
        output,
        omitted,
        incomplete,
        elapsed: started.elapsed(),
        notes,
    })
}

/// A tool error with the sandbox's notes after it, so what it changed is reported even when
/// the command didn't finish. (A run cancelled by the user drops the call's result: there
/// the backend's own log entries are what's left.)
fn with_notes(mut error: String, notes: &[String]) -> String {
    for note in notes {
        error.push_str(&format!("\n[{note}]"));
    }
    error
}

fn exit_of(status: ExitStatus) -> Exit {
    if let Some(code) = status.code() {
        return Exit::Code(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Exit::Signal(sig);
        }
    }
    Exit::Code(-1)
}

/// The first `head_max` bytes and the last `tail_max` bytes of a stream.
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    head_max: usize,
    tail_max: usize,
    total: u64,
}

impl Capture {
    fn new(max: usize) -> Self {
        let head_max = max * 2 / 5;
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            head_max,
            tail_max: max - head_max,
            total: 0,
        }
    }

    fn push(&mut self, mut bytes: &[u8]) {
        self.total += bytes.len() as u64;
        let room = self.head_max - self.head.len();
        if room > 0 {
            let n = room.min(bytes.len());
            self.head.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
        }
        if bytes.len() >= self.tail_max {
            self.tail.clear();
            self.tail.extend(&bytes[bytes.len() - self.tail_max..]);
        } else {
            let over = (self.tail.len() + bytes.len()).saturating_sub(self.tail_max);
            self.tail.drain(..over);
            self.tail.extend(bytes);
        }
    }

    /// The kept output and how many bytes were dropped between head and tail.
    fn text(&self) -> (String, u64) {
        let kept = (self.head.len() + self.tail.len()) as u64;
        let omitted = self.total - kept;
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        if omitted == 0 {
            let mut all = self.head.clone();
            all.extend(tail);
            return (String::from_utf8_lossy(&all).into_owned(), 0);
        }
        let head = String::from_utf8_lossy(trim_partial_end(&self.head));
        let tail = String::from_utf8_lossy(trim_partial_start(&tail));
        (
            format!("{head}\n\n[… {omitted} bytes of output omitted …]\n\n{tail}"),
            omitted,
        )
    }
}

/// Drops a multi-byte character cut off at the end.
fn trim_partial_end(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Err(e) if e.error_len().is_none() => &bytes[..e.valid_up_to()],
        _ => bytes,
    }
}

/// Reads `reader` to its end, passing on whole UTF-8 characters only: a character split
/// across reads is held back until it is complete, so it can't be cut by output from another
/// stream (stdout and stderr are read separately) landing in between.
fn read_chars(mut reader: impl Read, mut push: impl FnMut(&[u8])) {
    let mut buf = [0u8; 8192];
    let mut held = 0;
    loop {
        match reader.read(&mut buf[held..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let end = held + n;
                let keep = partial_char_len(&buf[..end]);
                if end > keep {
                    push(&buf[..end - keep]);
                }
                buf.copy_within(end - keep..end, 0);
                held = keep;
            }
        }
    }
    if held > 0 {
        push(&buf[..held]);
    }
}

/// How many bytes at the end of `bytes` start a UTF-8 character that isn't complete yet (at
/// most 3; 0 for anything else, invalid UTF-8 included).
fn partial_char_len(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let b = bytes[bytes.len() - back];
        if b & 0xC0 == 0x80 {
            continue;
        }
        let len = match b {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if len > back { back } else { 0 };
    }
    0
}

/// Drops the continuation bytes of a multi-byte character cut off at the start.
fn trim_partial_start(bytes: &[u8]) -> &[u8] {
    let skip = bytes
        .iter()
        .take(3)
        .take_while(|b| (**b & 0xC0) == 0x80)
        .count();
    &bytes[skip..]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs() -> (ShellDirs, PathBuf) {
        let base = std::env::temp_dir().join(format!("opengent-exec-{}", uuid::Uuid::new_v4()));
        let (home, tmp) = (base.join("home"), base.join("tmp"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        let base = std::fs::canonicalize(&base).unwrap();
        (
            ShellDirs {
                cwd: base.clone(),
                home: base.join("home"),
                tmp: base.join("tmp"),
            },
            base,
        )
    }

    fn limits(secs: u64) -> Limits {
        Limits {
            timeout: Duration::from_secs(secs),
            max_output: 20_000,
            pause: None,
        }
    }

    /// For commands that must finish: far beyond any shell start-up (a cold PowerShell on a
    /// busy CI runner takes many seconds), and free when the command is quick.
    fn finishes() -> Limits {
        limits(120)
    }

    /// What a failed assertion shows: how it ended, how long it took, what it printed.
    fn report(out: &CommandOutcome) -> String {
        format!(
            "exit {:?} after {:?}; output:\n{}",
            out.exit, out.elapsed, out.output
        )
    }

    /// Bytes in `path` (0 while it doesn't exist).
    fn size(path: &std::path::Path) -> u64 {
        std::fs::metadata(path).map_or(0, |m| m.len())
    }

    async fn sh(command: &str, limits: Limits) -> CommandOutcome {
        let (d, base) = dirs();
        let launch = shell_launch(command, &d, |n| std::env::var_os(n));
        let out = run(Confined::Launch(launch), limits, &CancellationToken::new())
            .await
            .unwrap();
        let _ = std::fs::remove_dir_all(base);
        out
    }

    /// Runs a [`quick_launch`] script (bash, or `cmd.exe` on Windows).
    async fn quick(command: &str, limits: Limits) -> CommandOutcome {
        let (d, base) = dirs();
        let out = run(
            Confined::Launch(quick_launch(command, &d)),
            limits,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let _ = std::fs::remove_dir_all(base);
        out
    }

    /// How long a heartbeat test waits for its command to be ready before it gives up.
    const READY_WITHIN: Duration = Duration::from_secs(60);

    /// How many beats (about one a second) a heartbeat lasts: past `READY_WITHIN` and the
    /// observation that follows, but finite, so a test that finds a survivor doesn't leave it
    /// running for good.
    const BEATS: u32 = 120;

    /// A [`quick_launch`] script that starts a background process appending a line to `beat`
    /// about once a second for `BEATS` beats, then goes on with `rest`. On Windows the beat is
    /// a `cmd.exe` loop whose `ping` is the wait, so its writer has a child of its own.
    fn with_beat(rest: &str) -> String {
        if cfg!(windows) {
            format!(
                "start /b cmd /d /c for /l %i in (1,1,{BEATS}) do @(echo x^>^>beat^& ping -n 2 127.0.0.1 ^>NUL)& {rest}"
            )
        } else {
            format!("(for i in $(seq {BEATS}); do echo x >> beat; sleep 1; done) & {rest}")
        }
    }

    /// Whether every path in `paths` had content within `READY_WITHIN`.
    async fn all_have_content(paths: &[&std::path::Path]) -> bool {
        tokio::time::timeout(READY_WITHIN, async {
            while paths.iter().any(|p| size(p) == 0) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok()
    }

    /// Asserts that `beat` has stopped growing: it doesn't change over four beats.
    async fn assert_beat_stopped(beat: &std::path::Path, what: &str) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let before = size(beat);
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(size(beat), before, "{what}");
    }

    /// The same command for Unix (bash) or Windows (PowerShell, or `cmd.exe` for [`quick`]).
    fn pick<'a>(bash: &'a str, ps: &'a str) -> &'a str {
        if cfg!(windows) {
            ps
        } else {
            bash
        }
    }

    #[tokio::test]
    async fn captures_exit_code_and_merged_output() {
        let out = sh(
            pick(
                "echo out; echo err >&2; exit 3",
                "Write-Output out; [Console]::Error.WriteLine('err'); exit 3",
            ),
            finishes(),
        )
        .await;
        assert_eq!(out.exit, Exit::Code(3), "{}", report(&out));
        assert!(
            out.output.contains("out") && out.output.contains("err"),
            "{}",
            out.output
        );
        assert_eq!(out.omitted, 0);
        assert!(!out.incomplete);

        let ok = sh(pick("true", "$null = 1"), finishes()).await;
        assert_eq!(ok.exit, Exit::Code(0), "{}", report(&ok));
        assert_eq!(ok.output.trim(), "");

        // A failing native program's code comes through, as from `bash -c`.
        let failed = sh(
            pick("/bin/bash -c 'exit 7'", "& $env:ComSpec /c exit 7"),
            finishes(),
        )
        .await;
        assert_eq!(failed.exit, Exit::Code(7), "{}", report(&failed));
    }

    /// A background process that left the process group (job control gives it its own) keeps
    /// the output open after the command ends. The call still returns, and lets go of the pipe:
    /// the process, which keeps writing, finds nobody reading any more (#112).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_detached_process_doesnt_keep_the_output_reader() {
        let (d, base) = dirs();
        let script = "set -m; (trap '' PIPE; for i in $(seq 300); do \
                      echo x 2>/dev/null || { echo closed > closed; exit; }; sleep 0.1; \
                      done) & echo started";
        let out = run(
            Confined::Launch(quick_launch(script, &d)),
            finishes(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(out.exit, Exit::Code(0), "{}", report(&out));
        assert!(out.output.contains("started"), "{}", report(&out));
        assert!(out.incomplete, "{}", report(&out));
        let closed = base.join("closed");
        let let_go = tokio::time::timeout(Duration::from_secs(10), async {
            while size(&closed) == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        assert!(let_go.is_ok(), "the output is still being read");
        let _ = std::fs::remove_dir_all(base);
    }

    /// The bootstrap holds the script losslessly and has nothing either command-line quoting
    /// (Rust's or mxc's) would escape, whatever the script contains.
    #[test]
    fn powershell_bootstrap_needs_no_escaping() {
        use base64::Engine as _;
        for script in [
            "",
            "Write-Output 'it''s'; \"q\" `\"x`\"; C:\\a\\ \\\\server\\share",
            "if (\n\t$x) { exit 7 }\r\n# ü ж 中文 😀",
        ] {
            let bootstrap = ps_bootstrap(script);
            assert!(!bootstrap.contains(['"', '\\']), "{script:?} → {bootstrap}");
            let encoded = bootstrap
                .strip_prefix(
                    ". ([scriptblock]::Create([Text.Encoding]::UTF8.GetString(\
                     [Convert]::FromBase64String('",
                )
                .and_then(|rest| rest.strip_suffix("'))))"))
                .unwrap_or_else(|| panic!("unexpected shape: {bootstrap}"));
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            assert_eq!(String::from_utf8(decoded).unwrap(), script);
        }
    }

    /// The bootstrap's payload, as it would appear in PowerShell's output if an error's
    /// location echoed the bootstrap line.
    #[cfg(windows)]
    fn payload(command: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .encode(format!("{PS_PRELUDE}{command}{PS_EPILOGUE}"))
    }

    /// The output is console text: no CLIXML, and none of the bootstrap's base64 (which
    /// would eat the output budget if an error's location echoed the whole line).
    #[cfg(windows)]
    fn assert_plain(command: &str, out: &CommandOutcome) {
        assert!(!out.output.contains("CLIXML"), "{}", out.output);
        assert!(!out.output.contains("_x000D_"), "{}", out.output);
        let payload = payload(command);
        assert!(!out.output.contains(&payload[..64]), "{}", out.output);
        assert!(out.output.len() < 4_000, "{}", report(out));
    }

    /// PowerShell's errors, warnings and host output come through as console text, not
    /// CLIXML (#143); non-ASCII text in the command survives the trip.
    #[cfg(windows)]
    #[tokio::test]
    async fn powershell_errors_are_plain_text() {
        let command =
            "Get-Content missing.txt; Write-Warning wärn; Write-Host höst; Write-Error boom";
        let out = sh(command, finishes()).await;
        assert_eq!(out.exit, Exit::Code(1), "{}", report(&out));
        assert_plain(command, &out);
        for text in [
            "Get-Content : Cannot find path",
            "WARNING: wärn",
            "höst",
            "boom",
        ] {
            assert!(out.output.contains(text), "{text}: {}", out.output);
        }

        // A thrown exception and a parse error in the model's command: exit 1, plain text.
        for (command, text) in [("throw 'kaböom'", "kaböom"), ("if (", "Missing")] {
            let out = sh(command, finishes()).await;
            assert_eq!(out.exit, Exit::Code(1), "{command}: {}", report(&out));
            assert_plain(command, &out);
            assert!(out.output.contains(text), "{command}: {}", out.output);
        }
    }

    /// A trivial command starts quickly. PowerShell without `PSModulePath` took ~22 s on
    /// every launch, eating most of the default 30 s timeout; with it, the first cmdlet still
    /// took ~17 s where big modules are installed (the Az modules on GitHub's runners) until
    /// the prelude imported its modules (#164), so the command uses one from each, and any
    /// error in either stops it. Only a second launch is timed, as the first on a fresh
    /// machine may be slow regardless.
    #[tokio::test]
    async fn the_shell_starts_quickly() {
        let (d, base) = dirs();
        let launch = shell_launch(
            pick(
                "echo ready",
                "$ErrorActionPreference = 'Stop'; $null = Get-Location; Write-Output 'ready'",
            ),
            &d,
            |n| std::env::var_os(n),
        );
        if cfg!(windows) {
            let module_path = launch.env.get(std::ffi::OsStr::new("PSModulePath"));
            assert!(
                module_path.is_some_and(|p| p.to_string_lossy().contains("WindowsPowerShell")),
                "{module_path:?}"
            );
        }
        let cancel = CancellationToken::new();
        let warm_up = run(Confined::Launch(launch.clone()), finishes(), &cancel)
            .await
            .unwrap();
        assert_eq!(warm_up.exit, Exit::Code(0), "{}", report(&warm_up));
        let out = run(Confined::Launch(launch), finishes(), &cancel)
            .await
            .unwrap();
        assert_eq!(out.exit, Exit::Code(0), "{}", report(&out));
        assert_eq!(out.output.trim(), "ready", "{}", report(&out));
        assert!(out.elapsed < Duration::from_secs(15), "{}", report(&out));
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn runs_in_the_working_directory_with_home_and_tmp_set() {
        let (d, base) = dirs();
        let command = pick(
            "pwd -P; echo \"$HOME\"; echo \"$TMPDIR\"",
            "(Get-Location).Path; $env:HOME; $env:USERPROFILE; $env:TEMP",
        );
        let launch = shell_launch(command, &d, |n| std::env::var_os(n));
        let out = run(
            Confined::Launch(launch),
            finishes(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(out.exit, Exit::Code(0), "{}", report(&out));
        let lines: Vec<&str> = out.output.lines().map(str::trim).collect();
        let shown = |p: &PathBuf| {
            p.display()
                .to_string()
                .trim_start_matches(r"\\?\")
                .to_owned()
        };
        assert_eq!(lines[0], shown(&d.cwd), "{}", out.output);
        assert!(lines.contains(&shown(&d.home).as_str()), "{}", out.output);
        assert!(lines.contains(&shown(&d.tmp).as_str()), "{}", out.output);
        let _ = std::fs::remove_dir_all(base);
    }

    /// The script sets `TEMP`, `TMP` and `LOCALAPPDATA` itself (a container's start changes
    /// them): quotes in their paths, typographic ones included, survive the quoting.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_shell_sets_its_folders_back_with_any_quotes_in_them() {
        assert_eq!(ps_literal("a'b\u{2019}c"), "'a''b\u{2019}\u{2019}c'");
        let (mut d, base) = dirs();
        d.tmp = base.join("it's \u{2018}t\u{2019}");
        d.home = base.join("\u{201A}h\u{201B}");
        std::fs::create_dir_all(&d.tmp).unwrap();
        std::fs::create_dir_all(&d.home).unwrap();
        let mut launch = shell_launch("$env:TEMP; $env:TMP; $env:LOCALAPPDATA", &d, |n| {
            std::env::var_os(n)
        });
        // What a container's start does.
        for name in ["TEMP", "TMP", "LOCALAPPDATA"] {
            launch
                .env
                .insert(name.into(), base.join("elsewhere").into());
        }
        let out = run(
            Confined::Launch(launch),
            finishes(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(out.exit, Exit::Code(0), "{}", report(&out));
        let tmp = plain(&d.tmp).display().to_string();
        let local = plain(&d.home).join(r"AppData\Local").display().to_string();
        let lines: Vec<&str> = out.output.lines().map(str::trim).collect();
        assert_eq!(lines, [&tmp, &tmp, &local], "{}", report(&out));
        let _ = std::fs::remove_dir_all(base);
    }

    /// What Windows PowerShell sets from `-ExecutionPolicy`, for its own process and children.
    const PS_POLICY_VAR: &str = "PSExecutionPolicyPreference";

    #[tokio::test]
    async fn app_environment_is_not_inherited() {
        let (d, base) = dirs();
        // A secret in the "app" environment the launch is built from never reaches the child.
        let launch = shell_launch(
            pick(
                "env",
                "Get-ChildItem Env: | ForEach-Object { \"$($_.Name)=$($_.Value)\" }",
            ),
            &d,
            |n| match n {
                "OPENGENT_TEST_SECRET" => Some("hunter2".into()),
                n => std::env::var_os(n),
            },
        );
        assert!(!launch
            .env
            .contains_key(std::ffi::OsStr::new("OPENGENT_TEST_SECRET")));
        // The launch never passes the execution policy variable on (whatever this process
        // has); PowerShell sets it itself from `-ExecutionPolicy`, checked below.
        assert!(
            !launch
                .env
                .keys()
                .any(|k| k.eq_ignore_ascii_case(PS_POLICY_VAR)),
            "{:?}",
            launch.env.keys()
        );
        let out = run(
            Confined::Launch(launch),
            finishes(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        // It must have run: empty output from a timeout would pass every check below.
        assert_eq!(out.exit, Exit::Code(0), "{}", report(&out));
        assert!(out.output.contains("PATH="), "{}", report(&out));
        assert!(!out.output.contains("hunter2"));
        // Nothing from this (test) process's real environment leaks either, except the
        // allowlist and what the shell sets itself. On Windows that includes the execution
        // policy variable, which this process also has when started from a PowerShell given
        // `-ExecutionPolicy`: it must be the launch's own `Bypass`.
        let mut shell_own = vec!["PWD", "OLDPWD", "SHLVL", "_", "PSModulePath"];
        if cfg!(windows) {
            let policy = out.output.lines().find_map(|l| {
                l.split_once('=')
                    .filter(|(k, _)| k.eq_ignore_ascii_case(PS_POLICY_VAR))
                    .map(|(_, v)| v.trim())
            });
            assert_eq!(policy, Some("Bypass"), "{}", report(&out));
            shell_own.push(PS_POLICY_VAR);
        }
        let child: Vec<String> = out
            .output
            .lines()
            .filter_map(|l| l.split_once('=').map(|(k, _)| k.to_ascii_uppercase()))
            .collect();
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy().to_ascii_uppercase();
            let allowed = PASS_THROUGH.iter().any(|p| p.eq_ignore_ascii_case(&name))
                || shell_own.iter().any(|p| p.eq_ignore_ascii_case(&name))
                || [
                    "HOME",
                    "TMPDIR",
                    "USERPROFILE",
                    "TEMP",
                    "TMP",
                    "APPDATA",
                    "LOCALAPPDATA",
                ]
                .contains(&name.as_str());
            if !allowed {
                assert!(
                    !child.contains(&name),
                    "`{name}` leaked into the command's env"
                );
            }
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_tree() {
        let (d, base) = dirs();
        // A grandchild appends to `beat` about once a second; the command writes `ready` once
        // it has started it, then outlasts the timeout (its wait outlasts `READY_WITHIN` too).
        // The clock is paused until both have content, so the timeout fires only once the
        // grandchild runs, however long the shell took to start.
        let (beat, ready) = (d.cwd.join("beat"), d.cwd.join("ready"));
        let command = with_beat(pick(
            "echo x > ready; sleep 120",
            "echo x>ready& ping -n 121 127.0.0.1 >NUL",
        ));
        let pause = Arc::new(Pause::default());
        let guard = pause.hold();
        let release = tokio::spawn({
            let (beat, ready) = (beat.clone(), ready.clone());
            async move {
                let in_time = all_have_content(&[&ready, &beat]).await;
                // Released either way, so a command that wasn't ready still ends.
                let released = Instant::now();
                drop(guard);
                (in_time, released)
            }
        });
        let out = run(
            Confined::Launch(quick_launch(&command, &d)),
            Limits {
                timeout: Duration::from_secs(1),
                max_output: 1_000,
                pause: Some(pause),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let returned = Instant::now();
        let (in_time, released) = release.await.unwrap();
        assert!(
            in_time,
            "the grandchild or `ready` didn't appear within {READY_WITHIN:?}: {}",
            report(&out)
        );
        assert_eq!(out.exit, Exit::TimedOut, "{}", report(&out));
        // The timeout fired a second after the release (not sooner: paused time counts for
        // nothing), and ending the tree didn't hang.
        let after_release = returned.duration_since(released);
        assert!(
            after_release >= Duration::from_millis(900) && after_release < Duration::from_secs(10),
            "timed out {after_release:?} after the release: {}",
            report(&out)
        );
        assert_beat_stopped(&beat, "a grandchild outlived the timeout").await;
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn background_processes_are_stopped_when_the_command_ends() {
        let (d, base) = dirs();
        // A background process appends to `beat` about once a second, for longer than the
        // command's timeout; the command waits (up to a minute) for its first beat, so it is
        // known to run, then ends. If the run waited for it, it would time out instead of
        // exiting; if it outlived the command, `beat` would keep growing. Neither depends on
        // how long the shell took to start.
        let beat = d.cwd.join("beat");
        let command = with_beat(pick(
            "for i in $(seq 600); do [ -s beat ] && break; sleep 0.1; done; echo started",
            "(for /l %i in (1,1,60) do @if not exist beat ping -n 2 127.0.0.1 >NUL)& echo started",
        ));
        let out = run(
            Confined::Launch(quick_launch(&command, &d)),
            Limits {
                // Past the command's own wait for the beat, short of the beat's lifetime.
                timeout: READY_WITHIN + Duration::from_secs(10),
                ..finishes()
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(
            out.exit,
            Exit::Code(0),
            "the run waited for the background process? {}",
            report(&out)
        );
        assert!(out.output.contains("started"), "{}", report(&out));
        assert!(
            size(&beat) > 0,
            "the background process never ran: {}",
            report(&out)
        );
        assert_beat_stopped(&beat, "a background process outlived the command").await;
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn cancelling_kills_the_tree() {
        let (d, base) = dirs();
        let launch = quick_launch(pick("sleep 30", "ping -n 31 127.0.0.1 >NUL"), &d);
        let cancel = CancellationToken::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            c.cancel();
        });
        let started = Instant::now();
        assert_eq!(
            run(Confined::Launch(launch), limits(20), &cancel)
                .await
                .unwrap_err(),
            "cancelled"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn a_paused_clock_holds_the_timeout_off() {
        // The command outlasts its timeout only by the time the clock was paused. The guard is
        // released a fixed time after the command has started (it writes `started` first), so
        // the shell's start-up time (a cold PowerShell takes seconds) can't decide the outcome:
        // held from before the spawn, it covers start-up and `RELEASE` of the sleep, which leaves
        // the clock running for the rest of it. Without the paused time credited, the timeout
        // would fire before the sleep ends.
        const TIMEOUT: Duration = Duration::from_secs(3);
        const SLEEP: Duration = Duration::from_secs(4);
        const RELEASE: Duration = Duration::from_millis(2_500);
        let (d, base) = dirs();
        let started = d.cwd.join("started");
        let pause = Arc::new(Pause::default());
        let guard = pause.hold();
        let held = pause.hold();
        drop(held);
        let release = tokio::spawn(async move {
            // Gives up eventually, so a command that never starts fails instead of hanging.
            for _ in 0..1_200 {
                if started.exists() {
                    tokio::time::sleep(RELEASE).await;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            drop(guard);
        });
        let command = pick(
            ": > started; sleep 4; echo done",
            "New-Item -ItemType File started | Out-Null; Start-Sleep -Seconds 4; Write-Output done",
        );
        let launch = shell_launch(command, &d, |n| std::env::var_os(n));
        let out = run(
            Confined::Launch(launch),
            Limits {
                timeout: TIMEOUT,
                max_output: 1_000,
                pause: Some(pause.clone()),
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let _ = std::fs::remove_dir_all(base);
        assert_eq!(out.exit, Exit::Code(0), "{}", report(&out));
        assert!(out.output.contains("done"), "{}", report(&out));
        assert!(out.elapsed >= SLEEP, "{}", report(&out));
        let (total, held) = pause.paused();
        assert!(
            !held,
            "the guard was still held when the command ended: {}",
            report(&out)
        );
        assert!(total >= RELEASE, "{total:?}");
        release.await.unwrap();

        // Without a pause, the same command times out.
        let out = sh(
            pick(
                "sleep 3; echo done",
                "Start-Sleep -Seconds 3; Write-Output done",
            ),
            Limits {
                timeout: Duration::from_millis(500),
                max_output: 1_000,
                pause: Some(Arc::new(Pause::default())),
            },
        )
        .await;
        assert_eq!(out.exit, Exit::TimedOut, "{}", report(&out));
    }

    #[tokio::test]
    async fn long_output_keeps_head_and_tail() {
        let out = quick(
            pick(
                "echo FIRST; for i in $(seq 1 20000); do echo line$i; done; echo LAST",
                "echo FIRST& (for /l %i in (1,1,20000) do @echo line%i)& echo LAST",
            ),
            Limits {
                max_output: 2_000,
                ..finishes()
            },
        )
        .await;
        assert_eq!(out.exit, Exit::Code(0), "{}", report(&out));
        assert!(out.output.starts_with("FIRST"), "{}", &out.output[..40]);
        assert!(out.output.trim_end().ends_with("LAST"));
        assert!(out.omitted > 100_000, "{}", out.omitted);
        assert!(out
            .output
            .contains(&format!("[… {} bytes of output omitted …]", out.omitted)));
        assert!(out.output.len() < 2_200);
    }

    #[tokio::test]
    async fn a_missing_program_is_an_error() {
        let (d, base) = dirs();
        let mut launch = shell_launch("x", &d, |n| std::env::var_os(n));
        launch.program = d.cwd.join("no-such-shell");
        let e = run(
            Confined::Launch(launch),
            limits(5),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(e.contains("couldn't be started"), "{e}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn capture_keeps_head_and_tail_on_char_boundaries() {
        let mut c = Capture::new(10);
        c.push(b"abcd");
        assert_eq!(c.text(), ("abcd".into(), 0));
        c.push(b"efghij");
        assert_eq!(c.text(), ("abcdefghij".into(), 0));
        c.push(b"klmnop");
        let (text, omitted) = c.text();
        assert_eq!(omitted, 6);
        assert!(
            text.starts_with("abcd\n") && text.ends_with("\nklmnop"),
            "{text}"
        );
        // A big chunk only keeps its end in the tail.
        let mut c = Capture::new(10);
        c.push(&[b'x'; 100]);
        assert_eq!(c.head.len(), 4);
        assert_eq!(c.tail.len(), 6);
        // Multi-byte characters cut at the edges are dropped, not mangled.
        let mut c = Capture::new(10);
        c.push("ééééé".as_bytes()); // 10 bytes
        c.push("ü-ü-ü-ü".as_bytes());
        let (text, _) = c.text();
        assert!(!text.contains('\u{FFFD}'), "{text}");
    }

    /// Gives back one byte per read, as a pipe can split anything.
    struct ByteByByte<'a>(&'a [u8]);

    impl Read for ByteByByte<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some((first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            buf[0] = *first;
            self.0 = rest;
            Ok(1)
        }
    }

    #[test]
    fn output_is_passed_on_in_whole_characters() {
        let text = "a é € 😀 b";
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        read_chars(ByteByByte(text.as_bytes()), |b| chunks.push(b.to_vec()));
        for chunk in &chunks {
            assert!(std::str::from_utf8(chunk).is_ok(), "{chunk:?}");
        }
        assert_eq!(chunks.concat(), text.as_bytes());
        // Invalid or cut-off bytes still all arrive.
        let bad = [b'x', 0xFF, 0x80, 0xE2, 0x82];
        let mut got = Vec::new();
        read_chars(ByteByByte(&bad), |b| got.extend_from_slice(b));
        assert_eq!(got, bad);
        assert_eq!(partial_char_len("😀".as_bytes()), 0);
        assert_eq!(partial_char_len(&"😀".as_bytes()[..3]), 3);
        assert_eq!(partial_char_len(&[b'a', 0xC3]), 1);
    }
}
