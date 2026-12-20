//! `run_command`: a shell command in the chat workspace (or a granted folder), through the
//! sandbox launch path (`crate::sandbox`). This file turns the model's arguments into a
//! `Launch` plus the run's `SandboxPolicy`, and the outcome into text for the model; the
//! dispatch (policies, the workspace lock) is in `host`.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use super::files::ToolDef;
use super::paths::{Access, PathResult, Root, Roots};
use super::{git, workspace};
use crate::domain::ToolAccess;
use crate::sandbox::proxy::{Refusal, Report};
use crate::sandbox::{shell_launch, Exit, Launch, Limits, Ran, SandboxPolicy, ShellDirs};
pub(crate) use crate::settings::RUN_COMMAND;

pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// How a sandbox refusal reads in a command's output, lowercase: `EPERM`. Matched anywhere
/// in the output, so a command that merely prints it gets the note too; the note is worded
/// for that.
#[cfg(not(windows))]
const SANDBOX_DENIALS: &[&str] = &["operation not permitted"];
/// `ERROR_ACCESS_DENIED` (cmd, Win32 programs, Python's `WinError 5`), .NET's "Access to the
/// path '…' is denied", Node's `EPERM`/`EACCES`, and `WSAEACCES` for a blocked socket.
#[cfg(windows)]
const SANDBOX_DENIALS: &[&str] = &[
    "access is denied",
    "access to the path",
    "operation not permitted",
    "permission denied",
    "forbidden by its access permissions",
];
/// How the note after a refused command names the error.
#[cfg(not(windows))]
const DENIAL_NAME: &str = "\"Operation not permitted\"";
#[cfg(windows)]
const DENIAL_NAME: &str = "An access error";
pub(crate) const MAX_TIMEOUT_MS: u64 = 600_000;

#[cfg(windows)]
const DESCRIPTION: &str = "Run a PowerShell command (Windows PowerShell 5.1, no profile, \
    non-interactive) in the chat workspace, or in `workdir`. Returns the exit code and stdout \
    and stderr combined; long output keeps its start and end. No input can be sent, so \
    interactive prompts fail. Stops after 30 s unless `timeout_ms` says otherwise (at most 10 \
    minutes); the command and every process it started are stopped at the timeout and when \
    it finishes, so don't start servers or other background processes. `$HOME` and `$env:TEMP` \
    are private folders in the workspace, and `$env:WORKSPACE` is its root; host paths in the \
    output are shown as `$env:WORKSPACE` and `@name`.";
#[cfg(not(windows))]
const DESCRIPTION: &str = "Run a bash command (`bash -c`) in the chat workspace, or in \
    `workdir`. Returns the exit code and stdout and stderr combined; long output keeps its \
    start and end. No input can be sent, so interactive prompts fail. Stops after 30 s unless \
    `timeout_ms` says otherwise (at most 10 minutes); the command and every process it started \
    are stopped at the timeout and when it finishes, so don't start servers or other \
    background processes. `$HOME` and `$TMPDIR` are private folders in the workspace, and \
    `$WORKSPACE` is its root; host paths in the output are shown as `$WORKSPACE` and `@name`.";

pub(crate) const TOOL: ToolDef = ToolDef {
    name: RUN_COMMAND,
    title: "Run command",
    description: DESCRIPTION,
    access: ToolAccess::Executes,
    parameters: || {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The command line to run." },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_MS,
                    "description": "Milliseconds before the command is stopped (default 30000, at most 600000)."
                },
                "workdir": {
                    "type": "string",
                    "description": "Folder to run in (default: the workspace root): a relative path, or `@name/...` for a granted folder, the only way a command reaches one."
                }
            },
            "required": ["command"]
        })
    },
};

/// A validated call.
#[derive(Debug)]
pub(crate) struct Request {
    pub command: String,
    pub timeout: Duration,
    pub workdir: Option<String>,
}

pub(crate) fn parse(args: &Value) -> PathResult<Request> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .ok_or("`command` is required and must be a string")?;
    if command.trim().is_empty() {
        return Err("`command` is empty".into());
    }
    if command.contains('\0') {
        return Err("`command` may not contain NUL characters".into());
    }
    let timeout_ms = match args.get("timeout_ms") {
        None | Some(Value::Null) => DEFAULT_TIMEOUT_MS,
        Some(v) => whole_number(v)
            .filter(|n| (1..=MAX_TIMEOUT_MS).contains(n))
            .ok_or_else(|| format!("`timeout_ms` must be an integer from 1 to {MAX_TIMEOUT_MS}"))?,
    };
    let workdir = match args.get("workdir") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err("`workdir` must be a string".into()),
    };
    Ok(Request {
        command: command.to_owned(),
        timeout: Duration::from_millis(timeout_ms),
        workdir,
    })
}

/// The workspace root in a command's environment (`WORKSPACE`), and how output shows it.
pub(crate) const WORKSPACE_VAR: &str = "WORKSPACE";
#[cfg(not(windows))]
pub(crate) const WORKSPACE_REF: &str = "$WORKSPACE";
#[cfg(windows)]
pub(crate) const WORKSPACE_REF: &str = "$env:WORKSPACE";

/// Calls refused once for naming a granted folder in the command text, by (command, workdir).
/// The same call again runs: `@name` may mean something else there (an npm scope, a CSS
/// rule, a decorator), and the model has no other way to say so.
#[derive(Debug, Default)]
pub(crate) struct AliasRefusals(std::sync::Mutex<std::collections::HashSet<u64>>);

impl AliasRefusals {
    /// The refusal for `req` (see [`alias_refusal`]), or `None` when it names no granted
    /// folder or was refused once already.
    pub(crate) fn check(&self, req: &Request, folders: &[Root]) -> Option<String> {
        let refusal = alias_refusal(&req.command, req.workdir.as_deref(), folders)?;
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&req.command, &req.workdir).hash(&mut h);
        let first = self.0.lock().expect("refusals lock").insert(h.finish());
        first.then_some(refusal)
    }
}

/// The refusal for a command whose text names a granted folder as `@name` (#247): the shell
/// sees only a word, so `find @Videos` fails, and a model rarely thinks of `workdir` after
/// that. Refused before it runs (or is put to the user), naming the folder and how to reach
/// it. A match is `@` at the start or after a character that can't be part of a word, path
/// or variable (so `user@Videos` and `$@` aren't), then a granted name (any case), then the
/// end, a separator or a character that can't continue the name.
fn alias_refusal(command: &str, workdir: Option<&str>, folders: &[Root]) -> Option<String> {
    if !command.contains('@') {
        return None;
    }
    let (folder, rest) = command.match_indices('@').find_map(|(at, _)| {
        let before = command[..at].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || "_-.$@{\\/".contains(c)) {
            return None;
        }
        let tail = &command[at + 1..];
        folders.iter().find_map(|f| {
            let a = f.alias.as_deref()?;
            let after = tail
                .get(..a.len())
                .filter(|head| head.eq_ignore_ascii_case(a))
                .map(|_| &tail[a.len()..])?;
            let continues = after
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || "_-.@".contains(c));
            (!continues).then_some((f, after))
        })
    })?;
    let name = folder.alias.as_deref().unwrap_or_default();
    let fix = match workdir.map(|w| w.trim_end_matches(['/', '\\'])) {
        Some(w) if w == format!("@{name}") => {
            // The path the model meant, relative to where it already runs.
            let sub = rest
                .strip_prefix(['/', '\\'])
                .and_then(|r| {
                    r.split(|c: char| c.is_whitespace() || "'\";|&)".contains(c))
                        .next()
                })
                .filter(|r| !r.is_empty());
            match sub {
                Some(sub) => format!(
                    "the command already runs in `@{name}`: write paths relative to it, such \
                     as `{sub}` for `@{name}/{sub}`"
                ),
                None => format!(
                    "the command already runs in `@{name}`: write `.` for it, and paths \
                     relative to it for what's inside"
                ),
            }
        }
        Some(w) => format!(
            "`workdir` (`{w}`) is where the command runs; to work in the granted folder, set \
             `workdir` to `@{name}` (or `@{name}/sub`) and use paths relative to it"
        ),
        None => format!(
            "to work in the granted folder, set `workdir` to `@{name}` (or `@{name}/sub`) and \
             use paths relative to it, such as `.`"
        ),
    };
    let read_only = if folder.writable {
        String::new()
    } else {
        format!(
            " `@{name}` is read-only: write any output to the workspace, through \
             `{WORKSPACE_REF}` (such as `{WORKSPACE_REF}/out.txt`)."
        )
    };
    Some(format!(
        "Not run: `@{name}` inside the command means nothing to the shell (only the file tools \
         and `workdir` understand it); {fix}.{read_only} If `@{name}` here isn't the folder \
         (such as an npm scope or a CSS rule), send the same call again unchanged and it runs \
         as written."
    ))
}

/// Host paths in a command's output, as the model addresses them: a granted folder as
/// `@name`, the workspace as [`WORKSPACE_REF`]. The model is never told where they are on
/// disk, and a command's output (`pwd`, error messages, `git rev-parse`) would otherwise
/// show it. Best effort: a command can still encode what it prints. Matched without regard
/// to ASCII case (in every form the command may see on Windows), longest first, and only
/// where the path ends: `/x/Videos2` is left alone for `/x/Videos`.
#[derive(Debug, Default)]
pub(crate) struct PathScrub {
    /// (ASCII-lowercased host path, replacement), longest first.
    rules: Vec<(String, String)>,
}

impl PathScrub {
    pub(crate) fn new(roots: &Roots) -> Self {
        let mut rules = Vec::new();
        let named = std::iter::once((&roots.workspace.path, WORKSPACE_REF.to_owned())).chain(
            roots
                .folders
                .iter()
                .filter_map(|f| Some((&f.path, format!("@{}", f.alias.as_ref()?)))),
        );
        for (path, to) in named {
            // A drive or filesystem root would replace every separator.
            if path.parent().is_none() {
                continue;
            }
            for form in path_forms(path) {
                rules.push((form.to_ascii_lowercase(), to.clone()));
            }
        }
        // Longest first, and equal forms side by side so `dedup_by` drops the repeats.
        rules.sort_by_key(|(from, _)| (std::cmp::Reverse(from.len()), from.clone()));
        rules.dedup_by(|a, b| a.0 == b.0);
        Self { rules }
    }

    pub(crate) fn apply(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (pattern, to) in &self.rules {
            // ASCII lowercasing keeps every byte offset, so matches index `out` too.
            let lower = out.to_ascii_lowercase();
            if !lower.contains(pattern.as_str()) {
                continue;
            }
            let mut next = String::with_capacity(out.len());
            let (mut copied, mut from) = (0, 0);
            while let Some(found) = lower[from..].find(pattern.as_str()) {
                let (start, end) = (from + found, from + found + pattern.len());
                let ends = !out[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-');
                if ends {
                    next.push_str(&out[copied..start]);
                    next.push_str(to);
                    copied = end;
                }
                from = end;
            }
            next.push_str(&out[copied..]);
            out = next;
        }
        out
    }
}

/// How a canonical path can appear in a command's output.
fn path_forms(path: &std::path::Path) -> Vec<String> {
    let full = path.display().to_string();
    let mut forms = vec![full.clone()];
    #[cfg(windows)]
    {
        let plain = crate::sandbox::plain(path).display().to_string();
        forms.push(plain.replace('\\', "/"));
        forms.push(plain);
    }
    // macOS: `/tmp`, `/var` and `/etc` are links into `/private`.
    #[cfg(target_os = "macos")]
    if let Some(rest) = full.strip_prefix("/private/") {
        forms.push(format!("/{rest}"));
    }
    forms
}

/// A JSON number with no fractional part, however it is written: `45000`, `45000.0` and
/// `4.5e4` are all 45000 (the app's approval card can't tell them apart, so neither does
/// this). Negative and fractional numbers are `None`.
fn whole_number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| {
        let f = v.as_f64()?;
        // `u64::MAX as f64` rounds up to 2^64, so `<` keeps the cast exact.
        (f >= 0.0 && f.fract() == 0.0 && f < u64::MAX as f64).then_some(f as u64)
    })
}

/// The launch and policy for `req`: the working directory resolves like every native path,
/// `HOME` and the temporary directory are private folders in the workspace, git commits as
/// `git::apply` says (with the author Settings saved last), and the policy covers the
/// workspace and granted folders and denies the app's data root, except for reading the
/// git settings `git::apply` wrote there.
pub(crate) fn prepare(
    roots: &Roots,
    req: &Request,
    data_root: PathBuf,
) -> PathResult<(Launch, SandboxPolicy)> {
    let cwd = match &req.workdir {
        None => roots.workspace.path.clone(),
        Some(w) => {
            let r = roots.resolve(w, Access::Read)?;
            if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_dir()) {
                return Err(format!("`{}` is not a folder", r.display));
            }
            r.path
        }
    };
    let (home, tmp) = workspace::command_dirs(&roots.workspace.path)
        .map_err(|e| format!("the command's home folder couldn't be prepared ({e})"))?;
    let mut launch = shell_launch(&req.command, &ShellDirs { cwd, home, tmp }, |name| {
        std::env::var_os(name)
    });
    #[cfg(windows)]
    let workspace = crate::sandbox::plain(&roots.workspace.path);
    #[cfg(not(windows))]
    let workspace = roots.workspace.path.clone();
    launch
        .env
        .insert(WORKSPACE_VAR.into(), workspace.into_os_string());
    let git_settings = git::apply(&mut launch.env, &data_root);
    let mut policy = SandboxPolicy::for_run(
        &roots.workspace.path,
        roots.folders.iter().map(|f| (f.path.clone(), f.writable)),
        vec![data_root],
    );
    policy.read.extend(git_settings);
    Ok((launch, policy))
}

/// Output kept from one command, from the run's result cap (characters; output is bytes,
/// which is never fewer).
pub(crate) fn limits(req: &Request, result_cap: usize) -> Limits {
    Limits {
        timeout: req.timeout,
        max_output: result_cap.saturating_sub(400).clamp(1_000, 100_000),
        pause: None,
    }
}

fn seconds(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s < 10.0 {
        format!("{s:.1} s")
    } else {
        format!("{s:.0} s")
    }
}

/// Whether `output` shows the kind of refusal the sandbox causes.
fn denied(output: &str) -> bool {
    let output = output.to_lowercase();
    SANDBOX_DENIALS.iter().any(|d| output.contains(d))
}

/// What a command's proxy let through and refused, for the model.
fn network_notes(report: &Report) -> String {
    let mut notes = String::new();
    if !report.reached.is_empty() {
        let reached: Vec<String> = report.reached.iter().map(ToString::to_string).collect();
        notes.push_str(&format!("\n[Network: reached {}.]", reached.join(", ")));
    }
    if !report.refused.is_empty() {
        let refused: Vec<String> = report
            .refused
            .iter()
            .map(|(t, r)| format!("{t} ({})", r.reason()))
            .collect();
        let allowable = report.refused.iter().any(|(_, r)| {
            matches!(
                r,
                Refusal::NotAllowed
                    | Refusal::NoAnswer
                    | Refusal::TooMany
                    | Refusal::PrivateAddress
            )
        });
        notes.push_str(&format!(
            "\n[Network: refused {}. Commands reach the network only through this proxy; \
             another tool or address won't get around it.{}]",
            refused.join("; "),
            if allowable {
                " If the task needs one of these domains, tell the user: they can allow it \
                 (⚒ Tools menu → Native tools → Network)."
            } else {
                ""
            }
        ));
    }
    if report.malformed > 0 {
        notes.push_str(&format!(
            "\n[Network: the proxy refused {} request(s) it couldn't read.]",
            report.malformed
        ));
    }
    notes
}

/// The model's view of a finished command; `network` is its proxy's report, if it had one.
/// A timeout is a tool error that still carries the output so far.
pub(crate) fn format(
    ran: &Ran,
    timeout: Duration,
    network: Option<&Report>,
    scrub: &PathScrub,
) -> PathResult<String> {
    let o = &ran.outcome;
    let output = if o.output.trim().is_empty() {
        "(no output)".to_owned()
    } else {
        scrub.apply(o.output.trim_end())
    };
    let mut notes = String::new();
    if o.incomplete {
        notes.push_str(
            "\n[A process that detached itself from the command was not stopped and still \
             held its output open; anything it printed afterwards is missing.]",
        );
    }
    for note in &o.notes {
        notes.push_str(&format!("\n[{note}]"));
    }
    // A model that takes a denial for a wrong path keeps probing; say what it is.
    if ran.enforced && denied(&o.output) {
        let network = if network.is_some() {
            "the network only through their proxy"
        } else {
            "no network"
        };
        notes.push_str(&format!(
            "\n[{DENIAL_NAME} here most likely means the sandbox blocked it: commands reach \
             only the workspace, granted folders and system locations, and {network}. Trying \
             another command or path won't get around it. If the user wants a folder outside \
             these, ask them to grant it (⚒ Tools menu → Native tools → Folders → Add \
             folder…).]"
        ));
    }
    if let Some(report) = network {
        notes.push_str(&network_notes(report));
    }
    match o.exit {
        Exit::TimedOut => Err(format!(
            "Timed out after {}; {}. Output so far:\n{output}{notes}",
            seconds(timeout),
            if o.incomplete {
                "the command and the processes it started were stopped, except one that \
                 detached itself (see the note below)"
            } else {
                "the command and every process it started were stopped"
            }
        )),
        Exit::Code(code) => Ok(format!(
            "Exit code: {code} ({})\n{output}{notes}",
            seconds(o.elapsed)
        )),
        Exit::Signal(sig) => Ok(format!(
            "Killed by signal {sig} ({})\n{output}{notes}",
            seconds(o.elapsed)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::paths::tests::tree;
    use crate::sandbox::CommandOutcome;

    #[test]
    fn run_command_is_badged_executes_not_destructive() {
        // Display only: `Destructive` is kept for MCP tools that declare it (#209).
        assert_eq!(TOOL.access, ToolAccess::Executes);
    }

    #[test]
    fn arguments_are_checked() {
        let r = parse(&json!({ "command": "ls" })).unwrap();
        assert_eq!(r.timeout, Duration::from_millis(DEFAULT_TIMEOUT_MS));
        assert!(r.workdir.is_none());
        let r =
            parse(&json!({ "command": "ls", "timeout_ms": 600000, "workdir": "@src" })).unwrap();
        assert_eq!(r.timeout, Duration::from_secs(600));
        assert_eq!(r.workdir.as_deref(), Some("@src"));
        // A whole number written as a float is the same timeout.
        for whole in [json!(45000.0), serde_json::from_str("4.5e4").unwrap()] {
            let r = parse(&json!({ "command": "ls", "timeout_ms": whole })).unwrap();
            assert_eq!(r.timeout, Duration::from_secs(45));
        }
        for bad in [
            json!({}),
            json!({ "command": "  " }),
            json!({ "command": 3 }),
            json!({ "command": "ls", "timeout_ms": 0 }),
            json!({ "command": "ls", "timeout_ms": 600001 }),
            json!({ "command": "ls", "timeout_ms": "10" }),
            json!({ "command": "ls", "timeout_ms": 1.5 }),
            json!({ "command": "ls", "timeout_ms": -1000.0 }),
            json!({ "command": "ls", "timeout_ms": 600001.0 }),
            json!({ "command": "ls", "timeout_ms": 1e300 }),
            json!({ "command": "ls", "workdir": 1 }),
        ] {
            assert!(parse(&bad).is_err(), "accepted {bad}");
        }
    }

    /// The tests' `format`: no host paths to replace.
    fn format(ran: &Ran, timeout: Duration, network: Option<&Report>) -> PathResult<String> {
        super::format(ran, timeout, network, &PathScrub::default())
    }

    fn folder(alias: &str, path: &str, writable: bool) -> Root {
        Root {
            alias: Some(alias.into()),
            path: path.into(),
            writable,
        }
    }

    fn req(command: &str, workdir: Option<&str>) -> Request {
        Request {
            command: command.into(),
            timeout: Duration::from_secs(1),
            workdir: workdir.map(str::to_owned),
        }
    }

    #[test]
    fn granted_folder_names_in_the_command_are_refused_with_the_fix() {
        let folders = [
            folder("Videos", "/x/Videos", false),
            folder("my-repo", "/x/my-repo", true),
        ];
        let refusal = |cmd: &str| alias_refusal(cmd, None, &folders);
        for cmd in [
            "find @Videos -iname \"*name*\"",
            "ls @Videos/clips",
            "ls '@Videos'",
            "cat \"@videos/a.txt\"",
            "cd @Videos && ls",
            "git -C @my-repo status",
            "Get-ChildItem @Videos\\clips",
            "ls @Videos;",
        ] {
            let e = refusal(cmd).unwrap_or_else(|| panic!("ran {cmd}"));
            assert!(e.starts_with("Not run:"), "{e}");
            assert!(e.contains("set `workdir` to `@"), "{e}");
            assert!(e.contains("send the same call again unchanged"), "{e}");
        }
        assert!(refusal("find @videos").unwrap().contains("`@Videos`"));
        for cmd in [
            "find . -name '*name*'",
            "git commit --author='a <me@Videos.example>'",
            "echo $@",
            "Invoke-Thing @args",
            "ls @Videos2 @Videos_old @Videos.bak @Videos-x",
            "ls @Pictures",
            "echo user@Videos",
            "ls ./@Videos",
        ] {
            assert_eq!(refusal(cmd), None, "{cmd}");
        }
        assert_eq!(alias_refusal("ls @Videos", None, &[]), None);
        // Only a read-only folder gets the note on where output goes.
        let ro = refusal("ls @Videos").unwrap();
        assert!(
            ro.contains("`@Videos` is read-only") && ro.contains(&format!("`{WORKSPACE_REF}/")),
            "{ro}"
        );
        assert!(!refusal("ls @my-repo").unwrap().contains("read-only"));
        // Elsewhere: `workdir` is named, and the fix is to change it.
        let other = alias_refusal("ls @Videos", Some("sub"), &folders).unwrap();
        assert!(
            other.contains("`workdir` (`sub`) is where the command runs")
                && other.contains("set `workdir` to `@Videos`"),
            "{other}"
        );
    }

    /// Already in the folder: the fix is the relative path, never the `workdir` it has.
    #[test]
    fn a_command_already_in_the_folder_is_told_the_relative_path() {
        let folders = [folder("Videos", "/x/Videos", true)];
        for (cmd, workdir, hint) in [
            (
                "ls @Videos/clips",
                "@Videos",
                "such as `clips` for `@Videos/clips`",
            ),
            (
                "ls '@Videos/a b'",
                "@Videos/",
                "such as `a` for `@Videos/a`",
            ),
            (
                "cat @Videos/x.txt|wc",
                "@Videos",
                "`x.txt` for `@Videos/x.txt`",
            ),
            ("find @Videos", "@Videos", "write `.` for it"),
        ] {
            let e = alias_refusal(cmd, Some(workdir), &folders).unwrap();
            assert!(
                e.contains("already runs in `@Videos`") && e.contains(hint),
                "{e}"
            );
            assert!(!e.contains("set `workdir`"), "circular: {e}");
        }
    }

    /// A refused call runs when the model sends it again unchanged; a changed one is checked
    /// afresh.
    #[test]
    fn the_same_call_again_runs_as_written() {
        let folders = [folder("acme", "/x/acme", false)];
        let refusals = AliasRefusals::default();
        let npm = req("npm i @acme/ui", None);
        assert!(refusals.check(&npm, &folders).is_some());
        assert!(refusals.check(&npm, &folders).is_none());
        assert!(refusals.check(&npm, &folders).is_none());
        assert!(refusals
            .check(&req("npm i @acme/ui", Some("sub")), &folders)
            .is_some());
        assert!(refusals.check(&req("ls", None), &folders).is_none());
    }

    #[test]
    fn host_paths_in_output_are_shown_as_the_model_addresses_them() {
        // A Unix-style test path as this platform writes it.
        let host = |p: &str| {
            if cfg!(windows) {
                format!(r"C:{}", p.replace('/', "\\"))
            } else {
                p.to_owned()
            }
        };
        let canonical = |p: &str| {
            if cfg!(windows) {
                format!(r"\\?\{}", host(p))
            } else {
                host(p)
            }
        };
        let roots = Roots {
            workspace: Root {
                alias: None,
                path: canonical("/data/ws/c1").into(),
                writable: true,
            },
            folders: vec![
                folder("Videos", &canonical("/Users/Sam/Videos"), false),
                // A folder that holds the workspace: the longer path wins.
                folder("data", &canonical("/data"), false),
            ],
        };
        let scrub = PathScrub::new(&roots);
        let sep = std::path::MAIN_SEPARATOR;
        for (raw, want) in [
            (host("/Users/Sam/Videos"), "@Videos".to_owned()),
            (
                format!("cd {}: x", host("/users/sam/videos/a.mp4")),
                format!("cd @Videos{sep}a.mp4: x"),
            ),
            (
                format!("'{}'.", host("/Users/Sam/Videos")),
                "'@Videos'.".to_owned(),
            ),
            (
                host("/data/ws/c1/.home"),
                format!("{WORKSPACE_REF}{sep}.home"),
            ),
            (host("/data/ws/c1"), WORKSPACE_REF.to_owned()),
            (host("/data/other"), format!("@data{sep}other")),
            (
                format!("{} {}", host("/Users/Sam/Videos2"), host("/data/ws/c12")),
                format!("{} @data{sep}ws{sep}c12", host("/Users/Sam/Videos2")),
            ),
            ("nothing here".to_owned(), "nothing here".to_owned()),
        ] {
            assert_eq!(scrub.apply(&raw), want, "{raw}");
        }
        if cfg!(windows) {
            assert_eq!(scrub.apply(r"\\?\C:\Users\Sam\Videos\a"), r"@Videos\a");
            assert_eq!(scrub.apply("C:/Users/Sam/Videos/a"), "@Videos/a");
        }
        // Command output is scrubbed; the app's own notes stay as they are.
        let text = super::format(
            &ran(Exit::Code(0), &host("/Users/Sam/Videos/a.mp4")),
            Duration::from_secs(1),
            None,
            &scrub,
        )
        .unwrap();
        assert!(text.ends_with(&format!("@Videos{sep}a.mp4")), "{text}");
    }

    #[test]
    fn workdir_resolves_like_other_native_paths() {
        let t = tree();
        let data = t.base.join("data");
        let req = |w: &str| Request {
            command: "pwd".into(),
            timeout: Duration::from_secs(1),
            workdir: Some(w.into()),
        };
        for bad in ["../out", "/etc", "~", "@nope"] {
            let e = prepare(&t.roots, &req(bad), data.clone()).unwrap_err();
            assert!(!e.contains(t.base.to_str().unwrap()), "no host paths: {e}");
        }
        std::fs::write(t.base.join("ws/file.txt"), "x").unwrap();
        assert!(prepare(&t.roots, &req("file.txt"), data.clone())
            .unwrap_err()
            .contains("not a folder"));
        let (launch, policy) = prepare(&t.roots, &req("sub"), data.clone()).unwrap();
        // (Compared canonically: Windows launches drop the `\\?\` prefix.)
        let canonical = |p: &std::ffi::OsStr| std::fs::canonicalize(p).unwrap();
        assert_eq!(
            canonical(launch.cwd.as_os_str()),
            t.roots.workspace.path.join("sub")
        );
        assert_eq!(policy.read_write[0], t.roots.workspace.path);
        assert_eq!(policy.deny, vec![data.clone()]);
        // `WORKSPACE` is the workspace root, wherever the command runs.
        let workspace = launch.env.get(std::ffi::OsStr::new(WORKSPACE_VAR)).unwrap();
        assert_eq!(canonical(workspace), t.roots.workspace.path);
        // HOME and the temp folder are private folders in the workspace.
        let home = launch.env.get(std::ffi::OsStr::new("HOME")).unwrap();
        assert!(canonical(home).starts_with(&t.roots.workspace.path));
        assert!(t.roots.workspace.path.join(".home").is_dir());
        assert!(t.roots.workspace.path.join(".tmp").is_dir());
        // Git's settings for the command are the app's, in its data root: readable, not
        // writable, and nothing is added to the workspace.
        let git = launch
            .env
            .get(std::ffi::OsStr::new("GIT_CONFIG_GLOBAL"))
            .unwrap();
        let settings = std::fs::canonicalize(&data).unwrap().join(git::CONFIG_DIR);
        assert_eq!(canonical(git), settings.join(git::CONFIG_FILE));
        assert_eq!(policy.read.last(), Some(&data.join(git::CONFIG_DIR)));
        assert!(!policy.read_write.iter().any(|p| p.starts_with(&data)));
        assert!(!t.roots.workspace.path.join(".gitconfig").exists());
        assert!(launch
            .env
            .contains_key(std::ffi::OsStr::new("GIT_COMMITTER_EMAIL")));
    }

    fn ran(exit: Exit, output: &str) -> Ran {
        Ran {
            outcome: CommandOutcome {
                exit,
                output: output.into(),
                omitted: 0,
                incomplete: false,
                elapsed: Duration::from_millis(1200),
                notes: Vec::new(),
            },
            enforced: false,
        }
    }

    #[test]
    fn sandbox_denials_are_explained_once() {
        let t = Duration::from_secs(30);
        let denied = if cfg!(windows) {
            "Get-Content : Access to the path 'C:\\x' is denied.\nAccess is denied."
        } else {
            "ls: /Users/x: Operation not permitted\nls: /Users: Operation not permitted"
        };
        let mut confined = ran(Exit::Code(1), denied);
        confined.enforced = true;
        let text = format(&confined, t, None).unwrap();
        assert!(
            text.starts_with("Exit code: 1") && text.contains(denied),
            "{text}"
        );
        assert_eq!(text.matches("the sandbox blocked it").count(), 1, "{text}");
        assert!(text.contains("Add folder…"), "{text}");
        // Not for unsandboxed commands, nor for sandboxed ones that weren't refused.
        assert!(!format(&ran(Exit::Code(1), denied), t, None)
            .unwrap()
            .contains("sandbox"));
        let mut fine = ran(Exit::Code(0), "ok");
        fine.enforced = true;
        assert!(!format(&fine, t, None).unwrap().contains("sandbox"));
    }

    #[test]
    fn the_sandboxs_notes_follow_the_output() {
        let t = Duration::from_secs(30);
        let mut r = ran(Exit::Code(0), "done");
        r.outcome.notes = vec!["Moved aside: a".into(), "Moved aside: b".into()];
        let text = format(&r, t, None).unwrap();
        assert!(
            text.ends_with("done\n[Moved aside: a]\n[Moved aside: b]"),
            "{text}"
        );
        // A timeout keeps them too.
        r.outcome.exit = Exit::TimedOut;
        assert!(format(&r, t, None)
            .unwrap_err()
            .contains("[Moved aside: b]"));
    }

    #[test]
    fn results_say_what_the_network_reached_and_refused() {
        use crate::sandbox::network::Target;
        let t = Duration::from_secs(30);
        let target = |s: &str| Target::parse_authority(s, None).unwrap();
        let report = Report {
            reached: vec![target("registry.npmjs.org:443")],
            refused: vec![
                (target("evil.example:443"), Refusal::Blocked),
                (target("cdn.example:443"), Refusal::NotAllowed),
            ],
            malformed: 2,
        };
        let text = format(&ran(Exit::Code(0), "ok"), t, Some(&report)).unwrap();
        assert!(
            text.contains("[Network: reached registry.npmjs.org:443.]"),
            "{text}"
        );
        assert!(
            text.contains("evil.example:443 (it is on the blocked domains in Settings)")
                && text.contains("cdn.example:443 (it isn't on the allowed domains)"),
            "{text}"
        );
        assert!(text.contains("they can allow it"), "{text}");
        assert!(text.contains("refused 2 request(s)"), "{text}");
        // Blocked alone: nothing the user can allow from the Tools menu.
        let blocked = Report {
            reached: vec![],
            refused: vec![(target("evil.example:443"), Refusal::Blocked)],
            malformed: 0,
        };
        let text = format(&ran(Exit::Code(6), ""), t, Some(&blocked)).unwrap();
        assert!(
            !text.contains("reached") && !text.contains("they can allow it"),
            "{text}"
        );
        // Nothing happened on the network: nothing to say.
        let quiet = format(&ran(Exit::Code(0), "ok"), t, Some(&Report::default())).unwrap();
        assert_eq!(quiet, "Exit code: 0 (1.2 s)\nok");
        // The denial note says what the network is.
        let denied = if cfg!(windows) {
            "Access is denied."
        } else {
            "Operation not permitted"
        };
        let mut confined = ran(Exit::Code(1), denied);
        confined.enforced = true;
        assert!(format(&confined, t, Some(&Report::default()))
            .unwrap()
            .contains("the network only through their proxy"));
        assert!(format(&confined, t, None)
            .unwrap()
            .contains("and no network"));
    }

    #[test]
    fn results_report_the_exit() {
        let t = Duration::from_secs(30);
        assert_eq!(
            format(&ran(Exit::Code(0), "hi\n"), t, None).unwrap(),
            "Exit code: 0 (1.2 s)\nhi"
        );
        assert_eq!(
            format(&ran(Exit::Code(2), ""), t, None).unwrap(),
            "Exit code: 2 (1.2 s)\n(no output)"
        );
        assert!(format(&ran(Exit::Signal(9), "x"), t, None)
            .unwrap()
            .starts_with("Killed by signal 9"));
        let mut detached = ran(Exit::TimedOut, "partial");
        detached.outcome.incomplete = true;
        let e = format(&detached, t, None).unwrap_err();
        assert!(!e.contains("every process"), "{e}");
        assert!(
            e.contains("except one that detached") && e.contains("was not stopped"),
            "{e}"
        );
        let e = format(&ran(Exit::TimedOut, "partial"), t, None).unwrap_err();
        assert!(e.contains("every process"), "{e}");
        assert!(
            e.starts_with("Timed out after 30 s") && e.ends_with("partial"),
            "{e}"
        );
    }
}
