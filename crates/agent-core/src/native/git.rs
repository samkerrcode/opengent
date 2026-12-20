//! Git's identity for `run_command`. A command's `HOME` is a private folder in the
//! workspace, so git sees none of the user's settings and has no identity of its own; the
//! host gives it one:
//!
//! - The committer is the app (`GIT_COMMITTER_NAME`/`_EMAIL`, which outrank any
//!   configuration), so commits made by commands can be told apart in `git log`. That is
//!   attribution, not proof: a command can set its own variables.
//! - The author is the identity the user chose in Settings, or the app's, in a global
//!   configuration file (`GIT_CONFIG_GLOBAL`). A repository's own `user.name` /
//!   `user.email` outrank a global one, so a repository that sets its own identity keeps
//!   it. (Author variables would override it.)
//!
//! That file is the app's, in its own folder of the data root (`CONFIG_DIR`), which a
//! sandbox lets commands read but not write; one file serves every chat (its include of
//! `~/.gitconfig` follows each command's `HOME`). So nothing is added to a workspace (a
//! repository there can't commit it, and no file of the user's is replaced), a command
//! can't put a link or a huge file where the host writes, and turning the setting off
//! (`refresh`, when Settings saves it) takes the user's name out of the one copy there is.
//! The file is written to a new temporary file and renamed over the old one, so a git
//! reading it never sees half of it.
//!
//! Every process that runs commands writes the file (the app, and the command line, which
//! loads its settings once per run), so the author is read from the settings file each
//! time, never from settings loaded earlier, and read again after writing (`refresh_from`):
//! whichever process writes last, the file ends up with the author Settings saved last.
//! Without a sandbox a command can change the file; it's written again before the next one.
//!
//! The user's own identity reaches the sandbox only as these two values. Settings fills it
//! in from their git settings on request (`read_user_identity`), read by the host and never
//! from inside a sandbox.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use ts_rs::TS;

use crate::config::{is_link_or_reparse, product};
use crate::settings::GitIdentity;

/// The folder of the data root that holds commands' global git configuration; granted to
/// every command read-only.
pub(crate) const CONFIG_DIR: &str = "command-git";

/// The configuration file in [`CONFIG_DIR`].
pub(crate) const CONFIG_FILE: &str = "gitconfig";

/// How many times `refresh_from` writes the file while the saved author keeps changing
/// before it writes the app's identity instead.
const REFRESH_TRIES: usize = 4;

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

/// The folder holding commands' git configuration.
pub(crate) fn config_dir(data_root: &Path) -> PathBuf {
    data_root.join(CONFIG_DIR)
}

/// Gives a command's environment its git identity: the app as committer, and the author
/// saved in Settings (or the app) through the global configuration file. Returns the
/// folder the command must be able to read. If the file can't be written, git reads
/// `~/.gitconfig` (in `.home`) as before, and a commit without an identity fails as it
/// would have.
pub(crate) fn apply(env: &mut BTreeMap<OsString, OsString>, data_root: &Path) -> Option<PathBuf> {
    let app = app_identity();
    env.insert("GIT_COMMITTER_NAME".into(), app.name.clone().into());
    env.insert("GIT_COMMITTER_EMAIL".into(), app.email.clone().into());
    match refresh(data_root) {
        Ok(path) => {
            #[cfg(windows)]
            let path = crate::sandbox::plain(&path);
            env.insert("GIT_CONFIG_GLOBAL".into(), path.into_os_string());
            Some(config_dir(data_root))
        }
        Err(e) => {
            tracing::warn!(error = %e, "couldn't write the commands' git settings");
            None
        }
    }
}

/// Writes the author saved in `data_root`'s settings file (or the app) into the
/// configuration file, unless it already says so, and returns the file's path. Settings
/// calls it when the author is saved, so a cleared identity doesn't wait for the next
/// command to leave the file.
pub(crate) fn refresh(data_root: &Path) -> std::io::Result<PathBuf> {
    refresh_from(data_root, || crate::settings::saved_git_author(data_root))
}

/// [`refresh`], with the saved author read by `saved`. The author is read again after each
/// write, and the file written again if it changed meanwhile: then a process that read
/// the settings just before the user saved them can't leave the old author behind, since
/// whoever saved them refreshes the file afterwards. If it keeps changing, the app's
/// identity is written, which never puts a name where the user didn't ask for one.
fn refresh_from(
    data_root: &Path,
    saved: impl Fn() -> Option<GitIdentity>,
) -> std::io::Result<PathBuf> {
    let dir = config_dir(data_root);
    let app = app_identity();
    let mut author = saved();
    for _ in 0..REFRESH_TRIES {
        let path = write_config(&dir, &config_text(author.as_ref().unwrap_or(&app)))?;
        let now = saved();
        if now == author {
            return Ok(path);
        }
        author = now;
    }
    write_config(&dir, &config_text(&app))
}

/// The configuration file: whatever the command's own `~/.gitconfig` says (`~` is the
/// command's `HOME`, its `.home`), then the author, which outranks it.
fn config_text(author: &GitIdentity) -> String {
    format!(
        "# Written by {app} for its commands, which can't change it. Put settings that\n\
         # should last in ~/.gitconfig (git config --file ~/.gitconfig ...).\n\
         [include]\n\
         \tpath = ~/.gitconfig\n\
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

/// Puts `text` in `dir`'s configuration file, unless the file already holds it (then it's
/// left alone, so a git reading it in another command can't stand in the way of the rename
/// on Windows), and returns its path.
fn write_config(dir: &Path, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(CONFIG_FILE);
    if holds(&path, text) {
        return Ok(path);
    }
    let tmp = dir.join(format!(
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

/// Whether `path` is a plain file holding exactly `text`. Reads at most one byte more than
/// `text`, whatever the file's size: it's checked before every command, and a command run
/// without a sandbox could have replaced it.
fn holds(path: &Path, text: &str) -> bool {
    let len = text.len() as u64;
    let plain = std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && !is_link_or_reparse(&m) && m.len() == len);
    let mut found = Vec::with_capacity(text.len() + 1);
    plain
        && std::fs::File::open(path)
            .and_then(|f| f.take(len + 1).read_to_end(&mut found))
            .is_ok()
        && found == text.as_bytes()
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
    read_identity(&[]).await
}

/// [`read_user_identity`], with `env` added to git's environment (tests point it at their
/// own settings).
async fn read_identity(env: &[(&str, &OsStr)]) -> Result<FoundGitIdentity, String> {
    Ok(FoundGitIdentity {
        name: read_global("user.name", env).await?,
        email: read_global("user.email", env).await?,
    })
}

async fn read_global(key: &str, env: &[(&str, &OsStr)]) -> Result<Option<String>, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["config", "--global", "--includes", "--get", key])
        .envs(env.iter().copied())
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
    use crate::native::workspace::HOME_DIR;
    use std::process::Command;

    /// A data root with one workspace (and its `.home`): `(data root, workspace)`.
    fn scratch() -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("opengent-git-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("workspaces/ws").join(HOME_DIR)).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        let ws = root.join("workspaces/ws");
        (root, ws)
    }

    /// What `dir` holds, by name.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn ada() -> GitIdentity {
        GitIdentity {
            name: "Ada \"the\" Lovelace; #1 \\o/".into(),
            email: "ada@example.com".into(),
        }
    }

    fn get(env: &BTreeMap<OsString, OsString>, k: &str) -> Option<OsString> {
        env.get(OsStr::new(k)).cloned()
    }

    /// Saves `author` as Settings would, in `root`'s settings file.
    fn save(root: &Path, author: Option<&GitIdentity>) {
        let doc = serde_json::json!({ "native_tools": { "git_author": author } });
        std::fs::write(
            root.join(crate::settings::FILE_NAME),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn the_app_commits_and_the_chosen_author_authors_from_the_apps_own_file() {
        let (root, ws) = scratch();
        save(&root, Some(&ada()));
        let mut env = BTreeMap::new();
        let grant = apply(&mut env, &root);
        assert_eq!(grant, Some(root.join(CONFIG_DIR)));
        let app = app_identity();
        assert_eq!(get(&env, "GIT_COMMITTER_NAME"), Some(app.name.into()));
        assert_eq!(get(&env, "GIT_COMMITTER_EMAIL"), Some(app.email.into()));
        let config = get(&env, "GIT_CONFIG_GLOBAL").expect("set");
        let file = root.join(CONFIG_DIR).join(CONFIG_FILE);
        assert_eq!(std::fs::canonicalize(&config).unwrap(), file);
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(
            text.contains("name = \"Ada \\\"the\\\" Lovelace; #1 \\\\o/\""),
            "{text}"
        );
        // The include comes first, so the author outranks the command's own settings.
        assert!(text.find("[include]") < text.find("[user]"), "{text}");
        assert!(text.contains("path = ~/.gitconfig"), "{text}");
        // Nothing is added to the workspace, so a repository there can't pick it up.
        assert_eq!(names(&ws), [HOME_DIR]);
        assert!(names(&ws.join(HOME_DIR)).is_empty());
        // Without a choice, the app is the author too.
        save(&root, None);
        let mut env = BTreeMap::new();
        apply(&mut env, &root);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains(&format!("email = \"{}\"", product().git_email)),
            "{text}"
        );
        assert!(!text.contains("ada@example.com"), "{text}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cleared_author_leaves_the_file_when_settings_saves_it() {
        let (root, _) = scratch();
        save(&root, Some(&ada()));
        let file = refresh(&root).unwrap();
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("ada@example.com"));
        // Settings refreshes the file when the author is cleared, before any command runs.
        save(&root, None);
        refresh(&root).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            !text.contains("ada@example.com") && !text.contains("Lovelace"),
            "{text}"
        );
        assert_eq!(names(&root.join(CONFIG_DIR)), [CONFIG_FILE]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_author_cleared_while_a_command_starts_isnt_written_back() {
        let (root, _) = scratch();
        let file = root.join(CONFIG_DIR).join(CONFIG_FILE);
        let text = || std::fs::read_to_string(&file).unwrap();
        // A command read the author just before the user turned it off: it writes the old
        // one, then finds it cleared and writes the app's.
        let reads = std::cell::Cell::new(0);
        let saved = || {
            reads.set(reads.get() + 1);
            (reads.get() == 1).then(ada)
        };
        refresh_from(&root, saved).unwrap();
        assert!(!text().contains("ada@example.com"), "{}", text());
        assert_eq!(reads.get(), 3);
        // An author that never settles: the app's identity, not the last one read.
        let flips = std::cell::Cell::new(false);
        let saved = || {
            flips.set(!flips.get());
            flips.get().then(ada)
        };
        refresh_from(&root, saved).unwrap();
        assert!(!text().contains("ada@example.com"), "{}", text());
        assert_eq!(names(&root.join(CONFIG_DIR)), [CONFIG_FILE]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_file_is_replaced_never_written_through_nor_read_whole() {
        let (root, _) = scratch();
        let dir = root.join(CONFIG_DIR);
        let file = dir.join(CONFIG_FILE);
        let text = config_text(&ada());
        write_config(&dir, &text).unwrap();
        assert!(holds(&file, &text));
        // Something else there (a command run without a sandbox can write it) is replaced.
        std::fs::write(&file, "[user]\n\tname = Someone\n").unwrap();
        assert!(!holds(&file, &text));
        write_config(&dir, &text).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        // So is a huge file that starts with the right text: its size says it's wrong, and
        // the check reads no more than one byte past the text anyway.
        let f = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        f.set_len(1 << 30).unwrap();
        drop(f);
        assert!(!holds(&file, &text));
        write_config(&dir, &text).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().len(), text.len() as u64);
        // A link is replaced, not followed.
        #[cfg(unix)]
        {
            let outside = root.join("outside");
            std::fs::write(&outside, &text).unwrap();
            std::fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(&outside, &file).unwrap();
            assert!(!holds(&file, &text));
            write_config(&dir, &config_text(&app_identity())).unwrap();
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), text);
            assert!(!std::fs::symlink_metadata(&file).unwrap().is_symlink());
        }
        // A folder in its place: not written, no identity file given, nothing left behind.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(write_config(&dir, &text).is_err());
        let mut env = BTreeMap::new();
        assert_eq!(apply(&mut env, &root), None);
        assert!(get(&env, "GIT_CONFIG_GLOBAL").is_none());
        assert!(get(&env, "GIT_COMMITTER_NAME").is_some());
        assert_eq!(names(&dir), [CONFIG_FILE]);
        std::fs::remove_dir_all(root).unwrap();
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

    /// A command's environment as `prepare` makes it, with `author` saved in Settings:
    /// `HOME` is the workspace's `.home`.
    fn command_env(
        root: &Path,
        ws: &Path,
        author: Option<&GitIdentity>,
    ) -> BTreeMap<OsString, OsString> {
        let home = ws.join(HOME_DIR);
        #[cfg(windows)]
        let home = crate::sandbox::plain(&home);
        let mut env = BTreeMap::new();
        env.insert(OsString::from("HOME"), home.into_os_string());
        save(root, author);
        apply(&mut env, root);
        env
    }

    #[test]
    fn git_commits_with_the_identity_and_a_repositorys_own_wins() {
        if !has_git() {
            eprintln!("skipped: no git");
            return;
        }
        let (root, ws) = scratch();
        // A repository in the workspace root itself.
        let repo = &ws;
        let env = command_env(&root, &ws, Some(&ada()));
        let log = |env: &BTreeMap<OsString, OsString>| {
            git(repo, env, &["log", "-1", "--format=%an <%ae>|%cn <%ce>"])
        };
        git(repo, &env, &["init", "-q"]);
        git(repo, &env, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let app = app_identity();
        let committer = format!("{} <{}>", app.name, app.email);
        assert_eq!(
            log(&env),
            format!("{} <{}>|{committer}", ada().name, ada().email)
        );
        // Nothing of the app's is there to stage.
        git(repo, &env, &["add", "-A"]);
        assert_eq!(git(repo, &env, &["status", "--porcelain"]), "");
        // The user turns their identity off: the next commit in the same chat is the app's.
        let off = command_env(&root, &ws, None);
        git(repo, &off, &["commit", "-q", "--allow-empty", "-m", "off"]);
        assert_eq!(log(&off), format!("{committer}|{committer}"));
        // The command's own ~/.gitconfig is still read, but doesn't set the author.
        std::fs::write(
            ws.join(HOME_DIR).join(".gitconfig"),
            "[user]\n\tname = Model\n[alias]\n\tci = commit\n",
        )
        .unwrap();
        let env = command_env(&root, &ws, Some(&ada()));
        git(repo, &env, &["ci", "-q", "--allow-empty", "-m", "two"]);
        assert!(log(&env).starts_with("Ada "), "{}", log(&env));
        // A repository's own identity outranks it; the committer is still the app.
        git(repo, &env, &["config", "user.name", "Work Name"]);
        git(repo, &env, &["config", "user.email", "work@example.com"]);
        git(
            repo,
            &env,
            &["commit", "-q", "--allow-empty", "-m", "three"],
        );
        assert_eq!(
            log(&env),
            format!("Work Name <work@example.com>|{committer}")
        );
        // And so does an identity given for one commit.
        git(
            repo,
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
        std::fs::remove_dir_all(root).unwrap();
    }

    /// What `read_identity` finds in a global settings file holding `config` (none if
    /// `None`), beside an `other` file holding `other`.
    async fn found_in(config: Option<&str>, other: &str) -> Result<FoundGitIdentity, String> {
        // Not canonical: Windows' `\\?\` paths aren't git's.
        let dir = std::env::temp_dir().join(format!("opengent-gitid-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("global");
        if let Some(config) = config {
            std::fs::write(&file, config).unwrap();
        }
        std::fs::write(dir.join("other"), other).unwrap();
        let found = read_identity(&[
            ("GIT_CONFIG_GLOBAL", file.as_os_str()),
            ("GIT_CONFIG_NOSYSTEM", OsStr::new("1")),
            ("HOME", dir.as_os_str()),
        ])
        .await;
        std::fs::remove_dir_all(dir).unwrap();
        found
    }

    #[tokio::test]
    async fn the_users_identity_is_read_from_their_git_settings() {
        if !has_git() {
            eprintln!("skipped: no git");
            return;
        }
        let both = |name: &str, email: &str| FoundGitIdentity {
            name: (!name.is_empty()).then(|| name.into()),
            email: (!email.is_empty()).then(|| email.into()),
        };
        let cases = [
            (
                Some("[user]\n\tname = \"  Ada Lovelace \"\n\temail = ada@example.com\n"),
                both("Ada Lovelace", "ada@example.com"),
            ),
            (Some("[user]\n\tname = Ada\n"), both("Ada", "")),
            (
                Some("[user]\n\temail = ada@example.com\n"),
                both("", "ada@example.com"),
            ),
            (Some("[core]\n\tautocrlf = false\n"), both("", "")),
            (None, both("", "")),
            // Included files count, as they do for the user's own git.
            (
                Some("[include]\n\tpath = other\n[user]\n\tname = Ada\n"),
                both("Ada", "work@example.com"),
            ),
        ];
        for (config, want) in cases {
            let found = found_in(config, "[user]\n\temail = work@example.com\n").await;
            assert_eq!(found, Ok(want), "{config:?}");
        }
        // Settings git can't read are an error, not "not set".
        let broken = found_in(Some("[user\n\tname = Ada\n"), "").await;
        assert_eq!(broken, Err("git couldn't read your settings".into()));
    }

    /// The real thing, with whatever this machine has: values are trimmed and never empty.
    #[tokio::test]
    #[ignore = "reads this machine's own git settings"]
    async fn this_machines_identity_is_read() {
        let found = read_user_identity().await.unwrap();
        for v in [&found.name, &found.email].into_iter().flatten() {
            assert!(!v.is_empty() && v.trim() == v, "{v:?}");
        }
    }
}
