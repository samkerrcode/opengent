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
use crate::sandbox::{
    shell_launch, CommandPython, Exit, Launch, Limits, Ran, SandboxPolicy, ShellDirs,
};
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
    let (folder, quoted, rest) = command.match_indices('@').find_map(|(at, _)| {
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
            let quoted = before.is_some_and(|c| "'\"`".contains(c));
            (!continues).then_some((f, quoted, after))
        })
    })?;
    let name = folder.alias.as_deref().unwrap_or_default();
    let fix = match workdir.map(|w| w.trim_end_matches(['/', '\\'])) {
        Some(w) if w == format!("@{name}") => match relative_example(quoted, rest) {
            Some(sub) => format!(
                "the command already runs in `@{name}`: write paths relative to it, such as \
                 `{sub}` for `@{name}/{sub}`, and `.` for the folder itself"
            ),
            None => format!(
                "the command already runs in `@{name}`: remove the `@{name}/` prefix and keep \
                 the rest of the path and its quoting as they are, and write `.` for the \
                 folder itself"
            ),
        },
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
             `{WORKSPACE_REF}` (such as `\"{WORKSPACE_REF}/out.txt\"`)."
        )
    };
    Some(format!(
        "Not run: `@{name}` inside the command means nothing to the shell (only the file tools \
         and `workdir` understand it); {fix}.{read_only} If `@{name}` here isn't the folder \
         (such as an npm scope or a CSS rule), send the same call again unchanged and it runs \
         as written."
    ))
}

/// How the app's data folder (outside the workspace) is shown in a command's result.
pub(crate) const APP_DATA_REF: &str = "[app data]";
/// How output shows the folders holding the Python installed only for the user, which
/// sandboxed commands may read on Windows (`sandbox::mxc::python`).
#[cfg(all(windows, feature = "native-sandbox"))]
const PYTHON_REF: &str = "[Python]";

/// The path after `@name/` in a command, as an example of what to write instead, when it
/// can be read without parsing the shell: not quoted, and ending plainly at whitespace or
/// an operator (no escape, quote or variable in it). `None` otherwise.
fn relative_example(quoted: bool, rest: &str) -> Option<&str> {
    if quoted {
        return None;
    }
    let path = rest.strip_prefix(['/', '\\'])?;
    let end = path
        .find(|c: char| c.is_whitespace() || ";|&)<>".contains(c))
        .unwrap_or(path.len());
    let sub = &path[..end];
    let plain =
        !sub.is_empty() && !sub.contains(['\'', '"', '`', '$', '(']) && !sub.ends_with('\\');
    plain.then_some(sub)
}

/// Host paths in a command's result, as the model addresses them: a granted folder as
/// `@name`, the workspace as [`WORKSPACE_REF`], and the rest of the app's data folder (git's
/// settings for commands are there) as [`APP_DATA_REF`]. The model is never told where they
/// are on disk, and a command's output (`pwd`, error messages, `git rev-parse`) or the
/// sandbox's notes would otherwise show it. Redaction, not a boundary: a path printed in a
/// form not listed here (encoded, escaped, cut by the output limit) gets through.
/// Matched without regard to ASCII case (in every form a command may see on Windows),
/// longest first, and only where the path ends: `/x/Videos2` and `/x/Videos.bak` are left
/// alone for `/x/Videos`, but a sentence's full stop ends it.
#[derive(Debug, Default)]
pub(crate) struct PathScrub {
    /// (ASCII-lowercased host path, replacement), longest first.
    rules: Vec<(String, String)>,
}

impl PathScrub {
    /// `data_root` is canonicalized here too (the run's roots already are), so this does
    /// I/O: build it once per run, off the async runtime.
    pub(crate) fn new(roots: &Roots, data_root: &std::path::Path) -> Self {
        let mut named: Vec<(PathBuf, String)> =
            vec![(roots.workspace.path.clone(), WORKSPACE_REF.to_owned())];
        named.extend(
            roots
                .folders
                .iter()
                .filter_map(|f| Some((f.path.clone(), format!("@{}", f.alias.as_ref()?)))),
        );
        named.push((data_root.to_path_buf(), APP_DATA_REF.to_owned()));
        if let Ok(canonical) = std::fs::canonicalize(data_root) {
            named.push((canonical, APP_DATA_REF.to_owned()));
        }
        // Python's own paths (tracebacks, `sys.prefix`) would show the user's account name.
        #[cfg(all(windows, feature = "native-sandbox"))]
        for home in crate::sandbox::python_homes() {
            named.extend(std::fs::canonicalize(&home).map(|c| (c, PYTHON_REF.to_owned())));
            named.push((home, PYTHON_REF.to_owned()));
        }
        let mut rules = Vec::new();
        for (path, to) in named {
            // A drive or filesystem root would replace every separator.
            if path.parent().is_none() {
                continue;
            }
            for form in path_forms(&path) {
                rules.push((form.to_ascii_lowercase(), to.clone()));
            }
        }
        // Longest first, and equal forms side by side so `dedup_by` drops the repeats.
        rules.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        rules.dedup_by(|a, b| a.0 == b.0);
        Self { rules }
    }

    pub(crate) fn apply(&self, text: &str) -> String {
        // Every rule holds a separator; most output has none of these paths.
        if self.rules.is_empty() || !text.contains(['/', '\\']) {
            return text.to_owned();
        }
        let mut out = text.to_owned();
        // ASCII lowercasing keeps every byte offset, so matches in `lower` index `out` too.
        // Replacements are ASCII, so both are rebuilt side by side, never re-lowercased.
        let mut lower = out.to_ascii_lowercase();
        for (pattern, to) in &self.rules {
            if !lower.contains(pattern.as_str()) {
                continue;
            }
            let (mut next, mut next_lower) = (String::new(), String::new());
            let (mut copied, mut from) = (0, 0);
            while let Some(found) = lower[from..].find(pattern.as_str()) {
                let (start, end) = (from + found, from + found + pattern.len());
                if path_ends(&out[end..]) {
                    next.push_str(&out[copied..start]);
                    next.push_str(to);
                    next_lower.push_str(&lower[copied..start]);
                    next_lower.push_str(&to.to_ascii_lowercase());
                    copied = end;
                }
                from = end;
            }
            if copied == 0 {
                continue;
            }
            next.push_str(&out[copied..]);
            next_lower.push_str(&lower[copied..]);
            (out, lower) = (next, next_lower);
        }
        out
    }
}

/// Whether a path matched just before `rest` ends there: `rest` doesn't go on with a name
/// character, or with a `.` that starts an extension (`.bak`, `.mp4`).
fn path_ends(rest: &str) -> bool {
    let name = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let mut chars = rest.chars();
    match chars.next() {
        Some('.') => !chars.next().is_some_and(name),
        Some(c) => !name(c),
        None => true,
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
        // As JSON or a debug string writes it.
        forms.push(plain.replace('\\', "\\\\"));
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

/// What a finished command had of the network, for its result.
#[derive(Clone, Copy)]
pub(crate) enum NetworkUse<'a> {
    /// None: the settings give commands none, or it ran unsandboxed.
    Off,
    /// Its own proxy, which reports this.
    Proxied(&'a Report),
    /// None, though the settings allow it: this computer's sandbox can't hold a command to a
    /// proxy. The run's instructions may have been written before that was checked.
    Unavailable,
}

/// The Python 3.N suggested to a user who needs one, unless a newer one is needed. Also in
/// [`python_note`] and the UI's `SUGGESTED_PYTHON`.
const SUGGESTED_PYTHON: u32 = 14;

/// What to do about a Python command Windows didn't find (#147), as a note; else empty. The
/// sandbox offers a python.org Python by the name `python` only, and can't start one that is
/// a Microsoft Store package, whose alias it hides: the error alone reads as if none were
/// installed, or as if the model should look for it.
#[cfg(any(windows, test))]
fn python_note(output: &str) -> &'static str {
    let output = output.to_ascii_lowercase();
    // PowerShell's error record, whose category line isn't translated, and cmd's message,
    // which is: under `cmd /c` on a Windows in another language there's no note.
    let missing = |name: &str| {
        [name.to_owned(), format!("{name}.exe")].iter().any(|n| {
            output.contains(&format!("objectnotfound: ({n}:string)"))
                || output.contains(&format!("'{n}' is not recognized"))
        })
    };
    if missing("python") {
        "\n[This command found no Python. Commands here can use one from python.org, installed \
         for this user or for everyone, but not the one packaged in the Microsoft Store, and \
         looking for it elsewhere won't help. If the task needs Python, ask the user to install \
         it themselves, for example with `winget install --id Python.Python.3.14 --scope \
         user`; the next command can then use it, without a restart.]"
    } else if ["py", "python3", "pip", "pip3"].into_iter().any(missing) {
        "\n[Only `python` is sure to work here: use it instead of `py` or `python3`, and \
         `python -m pip` instead of `pip`.]"
    } else {
        ""
    }
}

/// The lowest Python 3.N above `used` that pip said a version of a package needs, when that is
/// why it left the version out. `None` when only an older Python would do.
fn python_needed(output: &str, used: u32) -> Option<u32> {
    let output = output.to_ascii_lowercase();
    // `ERROR: Ignored the following versions that require a different python version: 0.2.0
    // Requires-Python >=3.11; 0.3.0 Requires-Python >=3.12`, on one line unless PowerShell
    // wrapped it.
    let ignored = output
        .split("require a different python version:")
        .skip(1)
        .flat_map(|rest| {
            let list = rest.split("error:").next().unwrap_or_default();
            list.split("requires-python").skip(1)
        });
    // `ERROR: Package 'x' requires a different Python: 3.9.0 not in '>=3.11'`.
    let refused = output
        .split("requires a different python:")
        .skip(1)
        .filter_map(|rest| rest.lines().next()?.split_once("not in"))
        .map(|(_, spec)| spec);
    ignored
        .chain(refused)
        .filter_map(|spec| {
            let spec = spec.split(';').next().unwrap_or_default();
            spec.split(',').filter_map(lower_bound).max()
        })
        .filter(|minor| *minor > used)
        .min()
}

/// The first Python 3.N that `clause` of a version specifier (`>=3.11`) lets through, if it
/// sets one.
fn lower_bound(clause: &str) -> Option<u32> {
    let clause = clause.trim_start_matches(|c: char| c.is_whitespace() || "'\"(".contains(c));
    let (above, version) = [(">=", 0), ("~=", 0), ("==", 0), (">", 1)]
        .iter()
        .find_map(|(op, above)| Some((above, clause.strip_prefix(op)?)))?;
    let minor = version.trim_start().strip_prefix("3.")?;
    let end = minor
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(minor.len());
    minor[..end].parse::<u32>().ok()?.checked_add(*above)
}

/// What to do about a package that needs a newer Python than `python` gives sandboxed
/// commands (#308), as a note. That can be older than the user's own, and pip's error reads
/// as if this were the only one to be had. `python` is asked only when pip said so.
pub(crate) fn python_version_note(
    output: &str,
    python: impl FnOnce() -> Option<CommandPython>,
) -> Option<String> {
    python_needed(output, 0)?;
    let python = python()?;
    let used = python.minor?;
    let needed = python_needed(output, used)?;
    let store = python.store_minor;
    // The user's own version if it will do, so both behave alike.
    let install = store
        .filter(|s| *s >= needed)
        .unwrap_or_else(|| needed.max(SUGGESTED_PYTHON));
    let store = store.map_or_else(String::new, |s| {
        format!(
            " The user also has Python 3.{s} from the Microsoft Store, which can't run in this \
             sandbox."
        )
    });
    let then = if python.on_path {
        format!(
            "Python 3.{used} comes first on the user's PATH, so they must also uninstall it or put the \
             new one ahead of it, and restart {}.",
            crate::config::product().display_name
        )
    } else {
        "The next command then uses it, without a restart.".to_owned()
    };
    Some(format!(
        "pip left out versions that need Python 3.{needed} or later; `python` here is Python \
         3.{used}.{store} Looking for another one won't help. If the task needs it, ask the \
         user to install a newer one themselves, for example with `winget install --id \
         Python.Python.3.{install} --scope user`. {then}"
    ))
}

/// The model's view of a finished command and its `network`. A timeout is a tool error that
/// still carries the output so far.
pub(crate) fn format(
    ran: &Ran,
    timeout: Duration,
    network: NetworkUse<'_>,
    scrub: &PathScrub,
) -> PathResult<String> {
    // The whole result: output, the sandbox's notes (which can name a repository's files)
    // and the app's own, so no source of text is left out by a later change.
    describe(ran, timeout, network)
        .map(|text| scrub.apply(&text))
        .map_err(|text| scrub.apply(&text))
}

/// [`format`] before host paths are replaced.
fn describe(ran: &Ran, timeout: Duration, network: NetworkUse<'_>) -> PathResult<String> {
    let o = &ran.outcome;
    let output = if o.output.trim().is_empty() {
        "(no output)".to_owned()
    } else {
        o.output.trim_end().to_owned()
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
        let network = match network {
            NetworkUse::Proxied(_) => "the network only through their proxy",
            NetworkUse::Off | NetworkUse::Unavailable => "no network",
        };
        notes.push_str(&format!(
            "\n[{DENIAL_NAME} here most likely means the sandbox blocked it: commands reach \
             only the workspace, granted folders and system locations, and {network}. Trying \
             another command or path won't get around it. If the user wants a folder outside \
             these, ask them to grant it (⚒ Tools menu → Native tools → Folders → Add \
             folder…).]"
        ));
    }
    #[cfg(windows)]
    if ran.enforced {
        notes.push_str(python_note(&o.output));
    }
    match network {
        NetworkUse::Off => {}
        NetworkUse::Proxied(report) => notes.push_str(&network_notes(report)),
        NetworkUse::Unavailable => notes.push_str(
            "\n[Network: none for commands here. This computer's sandbox failed the check that \
             it can keep them to the allowed domains, so downloads and package installs fail, \
             whatever the domain. If the task needs the network, tell the user.]",
        ),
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
        let network = network.map_or(NetworkUse::Off, NetworkUse::Proxied);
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
            ro.contains("`@Videos` is read-only")
                && ro.contains(&format!("`\"{WORKSPACE_REF}/out.txt\"`")),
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
        let generic = "remove the `@Videos/` prefix and keep the rest of the path and its quoting";
        for (cmd, workdir, hint) in [
            (
                "ls @Videos/clips",
                "@Videos",
                "such as `clips` for `@Videos/clips`",
            ),
            (
                "cat @Videos/x.txt|wc",
                "@Videos",
                "`x.txt` for `@Videos/x.txt`",
            ),
            (
                r"ls @Videos\a\b.mp4",
                "@Videos/",
                r"`a\b.mp4` for `@Videos/a\b.mp4`",
            ),
            // Quoted, escaped or variable paths aren't parsed: the rule, not an example.
            ("ls '@Videos/Family Holiday'", "@Videos", generic),
            ("ls \"@Videos/Family Holiday/a.mp4\"", "@Videos", generic),
            (r"ls @Videos/Family\ Holiday", "@Videos", generic),
            ("ls @Videos/$NAME", "@Videos", generic),
            ("find @Videos", "@Videos", generic),
        ] {
            let e = alias_refusal(cmd, Some(workdir), &folders).unwrap();
            assert!(
                e.contains("already runs in `@Videos`") && e.contains(hint),
                "{e}"
            );
            assert!(e.contains("`.` for the folder itself"), "{e}");
            assert!(!e.contains("set `workdir`"), "circular: {e}");
            assert!(!e.contains("`Family`"), "a quoted name cut short: {e}");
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

    // A Unix-style test path as this platform writes it.
    fn host(p: &str) -> String {
        if cfg!(windows) {
            format!(r"C:{}", p.replace('/', "\\"))
        } else {
            p.to_owned()
        }
    }

    fn canonical(p: &str) -> String {
        if cfg!(windows) {
            format!(r"\\?\{}", host(p))
        } else {
            host(p)
        }
    }

    /// The workspace `/data/ws/c1` in the app's data folder `/data`, and the granted folders
    /// `@Videos` and `@projects`.
    fn test_scrub() -> PathScrub {
        let roots = Roots {
            workspace: Root {
                alias: None,
                path: canonical("/data/ws/c1").into(),
                writable: true,
            },
            folders: vec![
                folder("Videos", &canonical("/Users/Sam/Videos"), false),
                folder("projects", &canonical("/projects"), false),
            ],
        };
        PathScrub::new(&roots, std::path::Path::new(&canonical("/data")))
    }

    #[test]
    fn host_paths_in_output_are_shown_as_the_model_addresses_them() {
        let scrub = test_scrub();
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
                format!("in {}. Next", host("/Users/Sam/Videos")),
                "in @Videos. Next".to_owned(),
            ),
            (
                host("/data/ws/c1/.home"),
                format!("{WORKSPACE_REF}{sep}.home"),
            ),
            (host("/data/ws/c1"), WORKSPACE_REF.to_owned()),
            // The rest of the data folder, such as commands' git settings.
            (
                format!("file:{}\tuser.name=x", host("/data/command-git/gitconfig")),
                format!("file:{APP_DATA_REF}{sep}command-git{sep}gitconfig\tuser.name=x"),
            ),
            (
                host("/data/ws/c12"),
                format!("{APP_DATA_REF}{sep}ws{sep}c12"),
            ),
            (host("/projects/app"), format!("@projects{sep}app")),
            // Siblings that only start the same way are someone else's paths.
            (host("/Users/Sam/Videos2"), host("/Users/Sam/Videos2")),
            (host("/Users/Sam/Videos-old"), host("/Users/Sam/Videos-old")),
            (host("/Users/Sam/Videos.bak"), host("/Users/Sam/Videos.bak")),
            (host("/Users/Sam/Videos.mp4"), host("/Users/Sam/Videos.mp4")),
            ("nothing here".to_owned(), "nothing here".to_owned()),
        ] {
            assert_eq!(scrub.apply(&raw), want, "{raw}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn every_windows_form_of_a_path_is_replaced() {
        let scrub = test_scrub();
        for (raw, want) in [
            (r"\\?\C:\Users\Sam\Videos\a", r"@Videos\a"),
            ("C:/Users/Sam/Videos/a", "@Videos/a"),
            (
                r#"{"p":"C:\\Users\\Sam\\Videos\\a"}"#,
                r#"{"p":"@Videos\\a"}"#,
            ),
        ] {
            assert_eq!(scrub.apply(raw), want, "{raw}");
        }
        // A share: its verbatim and plain forms.
        let share = Roots {
            workspace: Root {
                alias: None,
                path: r"\\?\C:\data\ws".into(),
                writable: true,
            },
            folders: vec![folder("Team", r"\\?\UNC\server\share\Team", false)],
        };
        let scrub = PathScrub::new(&share, std::path::Path::new(r"C:\data"));
        assert_eq!(scrub.apply(r"\\server\share\Team\x"), r"@Team\x");
        assert_eq!(scrub.apply(r"\\?\UNC\server\share\Team\x"), r"@Team\x");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_private_folder_is_also_replaced_by_its_link() {
        let roots = Roots {
            workspace: Root {
                alias: None,
                path: "/private/var/ws".into(),
                writable: true,
            },
            folders: vec![folder("t", "/private/tmp/t", false)],
        };
        let scrub = PathScrub::new(&roots, std::path::Path::new("/nonexistent/data"));
        assert_eq!(scrub.apply("/tmp/t/a /private/tmp/t/b"), "@t/a @t/b");
        assert_eq!(scrub.apply("/var/ws/x"), format!("{WORKSPACE_REF}/x"));
    }

    /// The whole result is scrubbed: output, the sandbox's notes (Windows' notes on moved git
    /// files name them by path), and a timeout's output so far.
    #[test]
    fn every_part_of_a_command_result_is_scrubbed() {
        let scrub = test_scrub();
        let sep = std::path::MAIN_SEPARATOR;
        let t = Duration::from_secs(1);
        let mut noted = ran(Exit::Code(0), &host("/Users/Sam/Videos/a.mp4"));
        noted.outcome.notes = vec![format!(
            "Moved aside {} while the command ran",
            host("/projects/repo/.git/config")
        )];
        let text = super::format(&noted, t, NetworkUse::Off, &scrub).unwrap();
        assert!(text.contains(&format!("@Videos{sep}a.mp4")), "{text}");
        assert!(
            text.contains(&format!(
                "Moved aside @projects{sep}repo{sep}.git{sep}config"
            )),
            "{text}"
        );
        assert!(
            !text.contains(&host("/Users")) && !text.contains(&host("/projects")),
            "{text}"
        );
        let timed_out = ran(Exit::TimedOut, &host("/data/ws/c1/out.log"));
        let e = super::format(&timed_out, t, NetworkUse::Off, &scrub).unwrap_err();
        assert!(e.contains(&format!("{WORKSPACE_REF}{sep}out.log")), "{e}");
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
    fn a_missing_python_is_explained() {
        let powershell = |name: &str| {
            format!(
                "{name} : Die Benennung \"{name}\" wurde nicht als Name eines Cmdlet erkannt.\n    \
                 + CategoryInfo          : ObjectNotFound: ({name}:String) [], \
                 CommandNotFoundException"
            )
        };
        let cmd = |name: &str| format!("'{name}' is not recognized as an internal or external");
        for name in ["python", "Python.exe"] {
            for output in [powershell(name), cmd(name)] {
                let note = python_note(&output);
                assert!(note.contains("winget install"), "{output}: {note}");
            }
        }
        for name in ["py", "python3", "pip", "pip3.exe"] {
            for output in [powershell(name), cmd(name)] {
                let note = python_note(&output);
                assert!(note.contains("python -m pip"), "{output}: {note}");
                assert!(!note.contains("winget"), "{output}: {note}");
            }
        }
        for output in [
            "hello",
            "python: can't open file 'x.py'",
            &powershell("pytest"),
        ] {
            assert_eq!(python_note(output), "", "{output}");
        }
        // Only the sandbox hides a Python that is there.
        #[cfg(windows)]
        {
            let t = Duration::from_secs(30);
            let mut ran = ran(Exit::Code(1), &powershell("python"));
            ran.enforced = true;
            assert!(format(&ran, t, None).unwrap().contains("winget"));
            ran.enforced = false;
            assert!(!format(&ran, t, None).unwrap().contains("winget"));
        }
    }

    #[test]
    fn a_package_that_needs_a_newer_python_is_explained() {
        let ignored = |list: &str| {
            format!(
                "ERROR: Ignored the following versions that require a different python version: \
                 {list}\r\nERROR: Could not find a version that satisfies the requirement x \
                 (from versions: none)\r\n"
            )
        };
        for (output, used, want) in [
            (ignored("0.2.0 Requires-Python >=3.11"), 9, Some(11)),
            (ignored("0.2.0 Requires-Python >=3.11"), 11, None),
            (
                ignored("2 Requires-Python >=3.12; 1 Requires-Python <4,>=3.10"),
                9,
                Some(10),
            ),
            (
                ignored("2 Requires-Python >=3.12; 1 Requires-Python <4,>=3.10"),
                10,
                Some(12),
            ),
            // Wrapped by PowerShell.
            (ignored("0.2.0\r\nRequires-Python \r\n>=3.11"), 9, Some(11)),
            (ignored("1 Requires-Python >3.10, !=3.12.1"), 9, Some(11)),
            (ignored("1 Requires-Python ~=3.11"), 9, Some(11)),
            (ignored("1 Requires-Python ==3.11.*"), 9, Some(11)),
            // An older one is needed, or a later patch release.
            (ignored("1.21.2 Requires-Python >=3.7,<3.11"), 12, None),
            (ignored("1 Requires-Python <3"), 9, None),
            (ignored("1 Requires-Python >=3.9.2"), 9, None),
            (
                "ERROR: Package 'x' requires a different Python: 3.9.0 not in '>=3.11'".into(),
                9,
                Some(11),
            ),
            (
                "ERROR: No matching distribution found for x".into(),
                9,
                None,
            ),
            ("Requires-Python: >=3.11".into(), 9, None),
        ] {
            assert_eq!(python_needed(&output, used), want, "3.{used}: {output}");
        }

        let output = ignored("0.2.0 Requires-Python >=3.11");
        let python = |minor, on_path, store_minor| {
            Some(CommandPython {
                found: true,
                minor,
                on_path,
                store_minor,
            })
        };
        let note = |python| python_version_note(&output, || python);
        let store = note(python(Some(9), false, Some(12))).unwrap();
        for part in [
            "need Python 3.11 or later",
            "`python` here is Python 3.9.",
            "3.12 from the Microsoft Store",
            "Python.Python.3.12 --scope user",
            "without a restart",
        ] {
            assert!(store.contains(part), "{part}: {store}");
        }
        // No Store Python is named where there's none, or suggested where it's too old.
        let plain = note(python(Some(9), false, None)).unwrap();
        assert!(!plain.contains("Store"), "{plain}");
        assert!(plain.contains("Python.Python.3.14 "), "{plain}");
        let older = note(python(Some(9), false, Some(10))).unwrap();
        assert!(older.contains("Python.Python.3.14 "), "{older}");
        // Installing one isn't enough where the user's `PATH` has the old one.
        let on_path = note(python(Some(9), true, None)).unwrap();
        assert!(on_path.contains("PATH"), "{on_path}");
        assert!(!on_path.contains("without a restart"), "{on_path}");

        assert_eq!(note(python(Some(12), false, None)), None);
        assert_eq!(note(python(None, true, None)), None);
        assert_eq!(note(None), None);
        // Nothing is looked up for other output.
        assert_eq!(python_version_note("ok", || unreachable!()), None);
    }

    #[cfg(all(windows, feature = "native-sandbox"))]
    #[test]
    fn the_users_python_folders_are_not_shown() {
        for home in crate::sandbox::python_homes() {
            let line = format!(
                r#"  File "{}\Python312\Lib\json\decoder.py", line 1"#,
                home.display()
            );
            assert_eq!(
                test_scrub().apply(&line),
                r#"  File "[Python]\Python312\Lib\json\decoder.py", line 1"#
            );
        }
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
        // Settings allow it but the sandbox can't hold a command to the proxy: the run's
        // instructions may say otherwise, so the result says so, whatever the output was.
        let text = super::format(
            &ran(Exit::Code(0), "ok"),
            t,
            NetworkUse::Unavailable,
            &PathScrub::default(),
        )
        .unwrap();
        assert!(text.contains("[Network: none for commands here."), "{text}");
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
