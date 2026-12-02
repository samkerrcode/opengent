//! `run_command`: a shell command in the chat workspace (or a granted folder), through the
//! sandbox launch path (`crate::sandbox`). This file turns the model's arguments into a
//! `Launch` plus the run's `SandboxPolicy`, and the outcome into text for the model; the
//! dispatch (policies, the workspace lock) is in `host`.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use super::files::ToolDef;
use super::paths::{Access, PathResult, Roots};
use super::workspace;
use crate::domain::ToolAccess;
use crate::sandbox::{shell_launch, Exit, Launch, Limits, Ran, SandboxPolicy, ShellDirs};
pub(crate) use crate::settings::RUN_COMMAND;

pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub(crate) const MAX_TIMEOUT_MS: u64 = 600_000;

#[cfg(windows)]
const DESCRIPTION: &str = "Run a PowerShell command (Windows PowerShell 5.1, no profile, \
    non-interactive) in the chat workspace, or in `workdir`. Returns the exit code and stdout \
    and stderr combined; long output keeps its start and end. No input can be sent, so \
    interactive prompts fail. Stops after 30 s unless `timeout_ms` says otherwise (at most 10 \
    minutes); the command and every process it started are stopped at the timeout and when \
    it finishes, so don't start servers or other background processes. `$HOME` and `$env:TEMP` \
    are private folders in the workspace.";
#[cfg(not(windows))]
const DESCRIPTION: &str = "Run a bash command (`bash -c`) in the chat workspace, or in \
    `workdir`. Returns the exit code and stdout and stderr combined; long output keeps its \
    start and end. No input can be sent, so interactive prompts fail. Stops after 30 s unless \
    `timeout_ms` says otherwise (at most 10 minutes); the command and every process it started \
    are stopped at the timeout and when it finishes, so don't start servers or other \
    background processes. `$HOME` and `$TMPDIR` are private folders in the workspace.";

pub(crate) const TOOL: ToolDef = ToolDef {
    name: RUN_COMMAND,
    title: "Run command",
    description: DESCRIPTION,
    access: ToolAccess::Destructive,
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
                    "description": "Folder to run in (default: the workspace root). A relative path, or `@folder/...` for a granted folder."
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
        Some(v) => v
            .as_u64()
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

/// The launch and policy for `req`: the working directory resolves like every native path,
/// `HOME` and the temporary directory are private folders in the workspace, and the policy
/// covers the workspace and granted folders and denies the app's data root.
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
    let launch = shell_launch(&req.command, &ShellDirs { cwd, home, tmp }, |name| {
        std::env::var_os(name)
    });
    let policy = SandboxPolicy::for_run(
        &roots.workspace.path,
        roots.folders.iter().map(|f| (f.path.clone(), f.writable)),
        vec![data_root],
    );
    Ok((launch, policy))
}

/// Output kept from one command, from the run's result cap (characters; output is bytes,
/// which is never fewer).
pub(crate) fn limits(req: &Request, result_cap: usize) -> Limits {
    Limits {
        timeout: req.timeout,
        max_output: result_cap.saturating_sub(400).clamp(1_000, 100_000),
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

/// The model's view of a finished command. A timeout is a tool error that still carries
/// the output so far.
pub(crate) fn format(ran: &Ran, timeout: Duration) -> PathResult<String> {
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
    fn arguments_are_checked() {
        let r = parse(&json!({ "command": "ls" })).unwrap();
        assert_eq!(r.timeout, Duration::from_millis(DEFAULT_TIMEOUT_MS));
        assert!(r.workdir.is_none());
        let r =
            parse(&json!({ "command": "ls", "timeout_ms": 600000, "workdir": "@src" })).unwrap();
        assert_eq!(r.timeout, Duration::from_secs(600));
        assert_eq!(r.workdir.as_deref(), Some("@src"));
        for bad in [
            json!({}),
            json!({ "command": "  " }),
            json!({ "command": 3 }),
            json!({ "command": "ls", "timeout_ms": 0 }),
            json!({ "command": "ls", "timeout_ms": 600001 }),
            json!({ "command": "ls", "timeout_ms": "10" }),
            json!({ "command": "ls", "workdir": 1 }),
        ] {
            assert!(parse(&bad).is_err(), "accepted {bad}");
        }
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
        assert_eq!(policy.deny, vec![data]);
        // HOME and the temp folder are private folders in the workspace.
        let home = launch.env.get(std::ffi::OsStr::new("HOME")).unwrap();
        assert!(canonical(home).starts_with(&t.roots.workspace.path));
        assert!(t.roots.workspace.path.join(".home").is_dir());
        assert!(t.roots.workspace.path.join(".tmp").is_dir());
    }

    fn ran(exit: Exit, output: &str) -> Ran {
        Ran {
            outcome: CommandOutcome {
                exit,
                output: output.into(),
                omitted: 0,
                incomplete: false,
                elapsed: Duration::from_millis(1200),
            },
            enforced: false,
        }
    }

    #[test]
    fn results_report_the_exit() {
        let t = Duration::from_secs(30);
        assert_eq!(
            format(&ran(Exit::Code(0), "hi\n"), t).unwrap(),
            "Exit code: 0 (1.2 s)\nhi"
        );
        assert_eq!(
            format(&ran(Exit::Code(2), ""), t).unwrap(),
            "Exit code: 2 (1.2 s)\n(no output)"
        );
        assert!(format(&ran(Exit::Signal(9), "x"), t)
            .unwrap()
            .starts_with("Killed by signal 9"));
        let mut detached = ran(Exit::TimedOut, "partial");
        detached.outcome.incomplete = true;
        let e = format(&detached, t).unwrap_err();
        assert!(!e.contains("every process"), "{e}");
        assert!(
            e.contains("except one that detached") && e.contains("was not stopped"),
            "{e}"
        );
        let e = format(&ran(Exit::TimedOut, "partial"), t).unwrap_err();
        assert!(e.contains("every process"), "{e}");
        assert!(
            e.starts_with("Timed out after 30 s") && e.ends_with("partial"),
            "{e}"
        );
    }
}
