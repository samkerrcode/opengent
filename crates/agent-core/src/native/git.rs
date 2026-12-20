//! Git's identity for `run_command`. A command's `HOME` is a private folder in the
//! workspace, so git sees none of the user's settings and has no identity of its own; the
//! host gives it one:
//!
//! - The committer is always the app (`GIT_COMMITTER_NAME`/`_EMAIL`, which outrank any
//!   configuration), so commits made by commands can be told apart in `git log`.
//! - The author is the identity the user chose in Settings, or the app's, in a global
//!   configuration file (`GIT_CONFIG_GLOBAL`). A repository's own `user.name` /
//!   `user.email` outrank a global one, so a repository that sets its own identity keeps
//!   it. (Author variables would override it.)
//!
//! The host writes that file outside any sandbox, so it goes in the workspace root and
//! nowhere deeper. A command can replace anything in the workspace (`.home` included) with
//! a link while the host works, but not the root itself. The file is created new (which
//! never follows a link) and renamed over the old entry (which replaces a link rather than
//! writing through it).
//!
//! The user's own identity reaches the sandbox only as these two values. Settings fills it
//! in from their git settings on request (`read_user_identity`), read by the host and never
//! from inside a sandbox.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use ts_rs::TS;

use super::workspace::HOME_DIR;
use crate::config::{is_link_or_reparse, product};
use crate::settings::GitIdentity;

/// The global git configuration file of a workspace's commands, in its root.
pub(crate) const CONFIG_FILE: &str = ".gitconfig";

/// How long reading the user's git settings may take.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The app's own identity: the committer of every command's commits, and their author
/// unless the user chose one.
pub fn app_identity() -> GitIdentity {
    GitIdentity {
        name: product().display_name.into(),
        email: product().git_email.into(),
    }
}

/// Gives a command's environment its git identity: the app as committer, and `author`
/// (or the app) through the workspace's global configuration file. If the file can't be
/// written, git reads `~/.gitconfig` (in `.home`) as before, and a commit without an
/// identity fails as it would have.
pub(crate) fn apply(
    env: &mut BTreeMap<OsString, OsString>,
    workspace: &Path,
    author: Option<&GitIdentity>,
) {
    let app = app_identity();
    env.insert("GIT_COMMITTER_NAME".into(), app.name.clone().into());
    env.insert("GIT_COMMITTER_EMAIL".into(), app.email.clone().into());
    match write_config(workspace, &config_text(author.unwrap_or(&app))) {
        Ok(path) => {
            #[cfg(windows)]
            let path = crate::sandbox::plain(&path);
            env.insert("GIT_CONFIG_GLOBAL".into(), path.into_os_string());
        }
        Err(e) => tracing::warn!(error = %e, "couldn't write the commands' git settings"),
    }
}

/// The configuration file: whatever the command's own `~/.gitconfig` says (a relative
/// include is read from this file's folder), then the author, which outranks it.
fn config_text(author: &GitIdentity) -> String {
    format!(
        "# Written by {app} before each command, so changes here don't last. Put settings\n\
         # that should last in ~/.gitconfig (git config --file ~/.gitconfig ...).\n\
         [include]\n\
         \tpath = {HOME_DIR}/.gitconfig\n\
         [user]\n\
         \tname = {name}\n\
         \temail = {email}\n",
        app = product().display_name,
        name = quote(&author.name),
        email = quote(&author.email),
    )
}

/// A git configuration value, quoted so `#`, `;` and surrounding spaces are kept. Settings
/// refuses control characters, so a value can't add a line.
fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' | '"' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Puts `text` in the workspace's configuration file, unless the file already holds it
/// (then it's left alone, so a git reading it in another command can't stand in the way of
/// the rename on Windows), and returns its path.
fn write_config(workspace: &Path, text: &str) -> std::io::Result<PathBuf> {
    let path = workspace.join(CONFIG_FILE);
    let regular =
        std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && !is_link_or_reparse(&m));
    if regular && std::fs::read(&path).is_ok_and(|b| b == text.as_bytes()) {
        return Ok(path);
    }
    let tmp = workspace.join(format!(
        "{CONFIG_FILE}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| path)
}

/// The name and email in the user's own git settings, for Settings to fill in. Either may
/// be missing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct FoundGitIdentity {
    pub name: Option<String>,
    pub email: Option<String>,
}

/// Reads `user.name` and `user.email` from the user's global git settings, by running
/// their git with the app's own environment (never in a sandbox). Only the two values are
/// read. An error says why git couldn't tell.
pub async fn read_user_identity() -> Result<FoundGitIdentity, String> {
    Ok(FoundGitIdentity {
        name: read_global("user.name").await?,
        email: read_global("user.email").await?,
    })
}

async fn read_global(key: &str) -> Result<Option<String>, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["config", "--global", "--includes", "--get", key])
        // Outside any repository, so none of its settings are read.
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = match tokio::time::timeout(READ_TIMEOUT, cmd.output()).await {
        Err(_) => return Err("git didn't answer in time".into()),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("git isn't installed, or the app can't find it".into())
        }
        Ok(Err(e)) => return Err(format!("git couldn't be run ({e})")),
        Ok(Ok(out)) => out,
    };
    match out.status.code() {
        Some(0) => {
            let value = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            Ok((!value.is_empty()).then_some(value))
        }
        // Not set.
        Some(1) => Ok(None),
        _ => Err("git couldn't read your settings".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opengent-git-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(HOME_DIR)).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn ada() -> GitIdentity {
        GitIdentity {
            name: "Ada \"the\" Lovelace; #1 \\o/".into(),
            email: "ada@example.com".into(),
        }
    }

    #[test]
    fn the_app_commits_and_the_chosen_author_authors() {
        let ws = scratch();
        let mut env = BTreeMap::new();
        apply(&mut env, &ws, Some(&ada()));
        let app = app_identity();
        let get = |k: &str| env.get(std::ffi::OsStr::new(k)).cloned();
        assert_eq!(get("GIT_COMMITTER_NAME"), Some(app.name.into()));
        assert_eq!(get("GIT_COMMITTER_EMAIL"), Some(app.email.into()));
        let config = get("GIT_CONFIG_GLOBAL").expect("set");
        assert_eq!(
            std::fs::canonicalize(&config).unwrap(),
            ws.join(CONFIG_FILE)
        );
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(
            text.contains("name = \"Ada \\\"the\\\" Lovelace; #1 \\\\o/\""),
            "{text}"
        );
        // The include comes first, so the author outranks the command's own settings.
        assert!(text.find("[include]") < text.find("[user]"), "{text}");
        // Without a choice, the app is the author too.
        let mut env = BTreeMap::new();
        apply(&mut env, &ws, None);
        let text = std::fs::read_to_string(ws.join(CONFIG_FILE)).unwrap();
        assert!(
            text.contains(&format!("email = \"{}\"", product().git_email)),
            "{text}"
        );
        std::fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn the_file_is_replaced_never_written_through() {
        let ws = scratch();
        let text = config_text(&ada());
        // Something else the command left there is replaced.
        std::fs::write(ws.join(CONFIG_FILE), "[user]\n\tname = Someone\n").unwrap();
        write_config(&ws, &text).unwrap();
        assert_eq!(std::fs::read_to_string(ws.join(CONFIG_FILE)).unwrap(), text);
        // A link is replaced, not followed.
        #[cfg(unix)]
        {
            let outside = ws.join("outside");
            std::fs::write(&outside, "keep").unwrap();
            std::fs::remove_file(ws.join(CONFIG_FILE)).unwrap();
            std::os::unix::fs::symlink(&outside, ws.join(CONFIG_FILE)).unwrap();
            write_config(&ws, &text).unwrap();
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
            assert!(!std::fs::symlink_metadata(ws.join(CONFIG_FILE))
                .unwrap()
                .is_symlink());
        }
        // A folder in its place: not written, and nothing left behind.
        std::fs::remove_file(ws.join(CONFIG_FILE)).unwrap();
        std::fs::create_dir(ws.join(CONFIG_FILE)).unwrap();
        assert!(write_config(&ws, &text).is_err());
        let mut env = BTreeMap::new();
        apply(&mut env, &ws, None);
        assert!(!env.contains_key(std::ffi::OsStr::new("GIT_CONFIG_GLOBAL")));
        assert!(env.contains_key(std::ffi::OsStr::new("GIT_COMMITTER_NAME")));
        let names: Vec<_> = std::fs::read_dir(&ws)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            names.iter().all(|n| !n.to_string_lossy().ends_with(".tmp")),
            "{names:?}"
        );
        std::fs::remove_dir_all(ws).unwrap();
    }

    /// Runs git in `repo` with `env` and nothing from the machine's git settings.
    fn git(repo: &Path, env: &BTreeMap<OsString, OsString>, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .current_dir(repo)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for k in [
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "EMAIL",
        ] {
            cmd.env_remove(k);
        }
        cmd.envs(env);
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn has_git() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn git_commits_with_the_identity_and_a_repositorys_own_wins() {
        if !has_git() {
            eprintln!("skipped: no git");
            return;
        }
        let ws = scratch();
        let mut env = BTreeMap::new();
        env.insert(OsString::from("HOME"), ws.join(HOME_DIR).into_os_string());
        apply(&mut env, &ws, Some(&ada()));
        let repo = ws.join("repo");
        std::fs::create_dir(&repo).unwrap();
        let log = |env: &BTreeMap<OsString, OsString>| {
            git(&repo, env, &["log", "-1", "--format=%an <%ae>|%cn <%ce>"])
        };
        git(&repo, &env, &["init", "-q"]);
        git(&repo, &env, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let app = app_identity();
        let committer = format!("{} <{}>", app.name, app.email);
        assert_eq!(
            log(&env),
            format!("{} <{}>|{committer}", ada().name, ada().email)
        );
        // The command's own ~/.gitconfig is still read, but doesn't set the author.
        std::fs::write(
            ws.join(HOME_DIR).join(".gitconfig"),
            "[user]\n\tname = Model\n[alias]\n\tci = commit\n",
        )
        .unwrap();
        git(&repo, &env, &["ci", "-q", "--allow-empty", "-m", "two"]);
        assert!(log(&env).starts_with("Ada "), "{}", log(&env));
        // A repository's own identity outranks it; the committer is still the app.
        git(&repo, &env, &["config", "user.name", "Work Name"]);
        git(&repo, &env, &["config", "user.email", "work@example.com"]);
        git(
            &repo,
            &env,
            &["commit", "-q", "--allow-empty", "-m", "three"],
        );
        assert_eq!(
            log(&env),
            format!("Work Name <work@example.com>|{committer}")
        );
        // And so does an identity given for one commit.
        git(
            &repo,
            &env,
            &[
                "-c",
                "user.name=Once",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "four",
            ],
        );
        assert!(
            log(&env).starts_with("Once <work@example.com>|"),
            "{}",
            log(&env)
        );
        std::fs::remove_dir_all(ws).unwrap();
    }

    #[tokio::test]
    async fn the_users_identity_is_read_from_their_git_settings() {
        if !has_git() {
            eprintln!("skipped: no git");
            return;
        }
        // Whatever this machine has: values are trimmed and never empty.
        let found = read_user_identity().await.unwrap();
        for v in [&found.name, &found.email].into_iter().flatten() {
            assert!(!v.is_empty() && v.trim() == v, "{v:?}");
        }
    }
}
