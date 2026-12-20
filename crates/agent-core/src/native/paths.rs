//! The single path resolver every native tool uses. Model paths are always relative to a
//! root — the chat's workspace, or a granted folder addressed as `@alias/...` — and are
//! resolved so the result provably stays inside that root, symlinks included. Errors name
//! only the model's own relative path, never a host path.

use std::fs::File;
use std::path::{Path, PathBuf};

/// One place tools may touch: the workspace or a granted folder. `path` is canonical.
#[derive(Debug, Clone)]
pub(crate) struct Root {
    /// `None` for the workspace.
    pub alias: Option<String>,
    pub path: PathBuf,
    pub writable: bool,
}

/// Every root a run may use.
#[derive(Debug, Clone)]
pub(crate) struct Roots {
    pub workspace: Root,
    pub folders: Vec<Root>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    Write,
}

/// A path inside a root.
#[derive(Debug, Clone)]
pub(crate) struct Resolved<'a> {
    pub root: &'a Root,
    /// Absolute host path. Never shown to the model.
    pub path: PathBuf,
    /// Relative path as the model should see it (`@alias/` prefix for folders).
    pub display: String,
}

impl Resolved<'_> {
    /// Whether this is the root itself.
    pub fn is_root(&self) -> bool {
        self.path == self.root.path
    }
}

/// Why a path was refused, worded for the model.
pub(crate) type PathResult<T> = std::result::Result<T, String>;

/// Splits a model path into an optional `@alias` and normal components, rejecting anything
/// that isn't a plain relative path.
fn lexical(input: &str) -> PathResult<(Option<&str>, Vec<&str>)> {
    let raw = input.trim();
    if raw.contains('\0') {
        return Err("paths may not contain NUL characters".into());
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(format!(
            "`{raw}` is absolute; use a path relative to the workspace (or `@folder/...`)"
        ));
    }
    // Drive (`C:`) and alternate-data-stream (`file:stream`) forms only mean something on
    // Windows; elsewhere a colon is an ordinary file-name character.
    if cfg!(windows) && raw.contains(':') {
        return Err(format!(
            "`{raw}` looks like a drive or stream path; use a relative path"
        ));
    }
    let mut parts: Vec<&str> = raw
        .split(['/', '\\'])
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    if parts.first().is_some_and(|c| c.starts_with('~')) {
        return Err(format!(
            "`{raw}`: `~` is not supported; use a relative path"
        ));
    }
    if parts.contains(&"..") {
        return Err(format!("`{raw}`: `..` is not allowed"));
    }
    let alias = if parts.first().is_some_and(|c| c.starts_with('@')) {
        parts.remove(0).strip_prefix('@')
    } else {
        None
    };
    Ok((alias, parts))
}

impl Roots {
    /// Resolves `input` for `access`. Writes need a writable root and a final component
    /// that isn't a symlink, and in a granted folder may not go through a `.git` folder
    /// ([`is_git_name`]). Everything that exists along the path must canonicalize to a
    /// place under the same root.
    pub fn resolve(&self, input: &str, access: Access) -> PathResult<Resolved<'_>> {
        let (alias, parts) = lexical(input)?;
        let root = match alias {
            None => &self.workspace,
            Some(a) => self
                .folders
                .iter()
                .find(|f| f.alias.as_deref() == Some(a))
                .ok_or_else(|| {
                    let known: Vec<String> = self
                        .folders
                        .iter()
                        .filter_map(|f| f.alias.as_ref().map(|a| format!("@{a}")))
                        .collect();
                    let mut e = if known.is_empty() {
                        format!("unknown folder `@{a}`; no folders are granted")
                    } else {
                        format!("unknown folder `@{a}`; granted: {}", known.join(", "))
                    };
                    if let Some(hint) = self.workspace_hint(a, &parts) {
                        e.push_str(&hint);
                    }
                    e
                })?,
        };
        let display = match (&root.alias, parts.is_empty()) {
            (Some(a), true) => format!("@{a}"),
            (Some(a), false) => format!("@{a}/{}", parts.join("/")),
            (None, true) => ".".into(),
            (None, false) => parts.join("/"),
        };
        if access == Access::Write && !root.writable {
            return Err(format!(
                "`{display}` is in a read-only folder; the user can make it read-write in the Tools menu"
            ));
        }
        let mut lexical_path = root.path.clone();
        lexical_path.extend(&parts);

        // Canonicalize the deepest existing ancestor; the rest doesn't exist yet.
        let mut existing = lexical_path.as_path();
        let mut missing = Vec::new();
        loop {
            match std::fs::symlink_metadata(existing) {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    missing.push(existing.file_name().unwrap_or_default().to_owned());
                    existing = existing
                        .parent()
                        .ok_or_else(|| format!("`{display}` can't be resolved"))?;
                }
                Err(_) => return Err(format!("`{display}` can't be accessed")),
            }
        }
        let canon = std::fs::canonicalize(existing)
            .map_err(|_| format!("`{display}` points to something that doesn't exist"))?;
        if !canon.starts_with(&root.path) {
            return Err(format!(
                "`{display}` leads outside the {} through a symlink",
                where_(root)
            ));
        }
        let mut path = canon;
        path.extend(missing.iter().rev());
        if access == Access::Write {
            if path == root.path {
                return Err(format!("`{display}` is a folder, not a file"));
            }
            if std::fs::symlink_metadata(&lexical_path).is_ok_and(|m| m.file_type().is_symlink())
                || std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(format!(
                    "`{display}` is a symlink; write to its target instead"
                ));
            }
            // Checked on the resolved path, so a link to `.git` inside the folder is caught.
            if root.alias.is_some()
                && path
                    .strip_prefix(&root.path)
                    .is_ok_and(|rel| rel.components().any(|c| is_git_name(c.as_os_str())))
            {
                return Err(format!(
                    "`{display}` is in a git folder (`.git`), which can't be written in a granted folder: \
                     hooks and configuration there would run outside the sandbox"
                ));
            }
        }
        Ok(Resolved {
            root,
            path,
            display,
        })
    }

    /// For an unknown alias `@name`: when `name` is a folder or file in the workspace, a
    /// hint to use the workspace path without `@` (a model may take `inputs/` for an alias).
    /// `name` is resolved by the workspace branch of [`Roots::resolve`], so the same
    /// containment rules apply and nothing outside the workspace is looked at or named.
    fn workspace_hint(&self, name: &str, rest: &[&str]) -> Option<String> {
        // Only a plain workspace name is looked up, never another alias: `@@x` would come
        // back here as `@x`, and `lexical` trims, so `@ @x` would too (and `@ inputs` must not
        // be answered for `inputs`). `@` alone names the workspace root.
        if name.is_empty() || name != name.trim() || name.starts_with('@') {
            return None;
        }
        let found = self.resolve(name, Access::Read).ok()?;
        if found.is_root() {
            return None;
        }
        let meta = std::fs::metadata(&found.path).ok()?;
        if meta.is_dir() {
            let mut path = vec![found.display.as_str()];
            path.extend(rest);
            Some(format!(
                ". `{}/` is a folder in the workspace: use `{}` (no `@`)",
                found.display,
                path.join("/")
            ))
        } else if meta.is_file() && rest.is_empty() {
            Some(format!(
                ". `{0}` is a file in the workspace: use `{0}` (no `@`)",
                found.display
            ))
        } else {
            // `@a.txt/out.csv` gets no hint: `a.txt` alone would drop part of the path and
            // could steer a write onto an unrelated file. Sockets, FIFOs and the like aren't
            // files the tools can use.
            None
        }
    }
}

/// Whether a file name is one git reads as `.git`: any case (APFS, HFS+ and NTFS are
/// usually case-insensitive), with characters HFS+ ignores in names, with trailing dots
/// and spaces (dropped by Windows), or as its NTFS short name `git~1`. The same forms git
/// itself refuses to check out (`core.protectHFS`, `core.protectNTFS`).
pub(crate) fn is_git_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    let kept: String = name
        .chars()
        .filter(|c| !matches!(c, '\u{200C}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{206A}'..='\u{206F}' | '\u{FEFF}'))
        .collect();
    let trimmed = kept.trim_end_matches(['.', ' ']);
    trimmed.eq_ignore_ascii_case(".git") || trimmed.eq_ignore_ascii_case("git~1")
}

fn where_(root: &Root) -> String {
    match &root.alias {
        Some(a) => format!("folder `@{a}`"),
        None => "workspace".into(),
    }
}

/// Opens a resolved regular file for reading, then re-checks that the opened file is still
/// the one at that path inside the root — closing a swap between resolving and opening.
pub(crate) fn open_read(r: &Resolved<'_>) -> PathResult<File> {
    let fail = || format!("`{}` can't be read", r.display);
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Opening a FIFO read-only can otherwise wait forever for a writer. The handle is
        // validated as a regular file immediately below, so nonblocking mode only affects
        // special files (it is ignored for regular files).
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(&r.path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("`{}` doesn't exist", r.display),
        _ => fail(),
    })?;
    let opened = file.metadata().map_err(|_| fail())?;
    if !opened.is_file() {
        return Err(format!("`{}` is not a file", r.display));
    }
    let again = std::fs::canonicalize(&r.path).map_err(|_| fail())?;
    if again != r.path || !again.starts_with(&r.root.path) {
        return Err(fail());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = std::fs::metadata(&r.path).map_err(|_| fail())?;
        if (now.dev(), now.ino()) != (opened.dev(), opened.ino()) {
            return Err(fail());
        }
    }
    Ok(file)
}

/// Relative display of `path` (somewhere under `root`) as the model sees it.
pub(crate) fn display_of(root: &Root, path: &Path) -> String {
    let rel = path
        .strip_prefix(&root.path)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    match (&root.alias, rel.is_empty()) {
        (Some(a), true) => format!("@{a}"),
        (Some(a), false) => format!("@{a}/{rel}"),
        (None, true) => ".".into(),
        (None, false) => rel,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub struct Tree {
        pub roots: Roots,
        pub base: PathBuf,
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    /// `base/ws` (workspace), `base/ro` (`@ro`, read-only), `base/rw` (`@rw`), `base/out`.
    pub fn tree() -> Tree {
        let base = std::env::temp_dir().join(format!("opengent-paths-{}", uuid::Uuid::new_v4()));
        for d in ["ws/sub", "ro", "rw", "out"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let base = std::fs::canonicalize(&base).unwrap();
        std::fs::write(base.join("ws/a.txt"), "a").unwrap();
        std::fs::write(base.join("ro/r.txt"), "r").unwrap();
        std::fs::write(base.join("out/secret.txt"), "s").unwrap();
        let root = |p: &str, alias: Option<&str>, writable| Root {
            alias: alias.map(str::to_owned),
            path: base.join(p),
            writable,
        };
        Tree {
            roots: Roots {
                workspace: root("ws", None, true),
                folders: vec![root("ro", Some("ro"), false), root("rw", Some("rw"), true)],
            },
            base,
        }
    }

    #[test]
    fn plain_relative_paths_resolve_inside_their_root() {
        let t = tree();
        let r = t.roots.resolve("a.txt", Access::Read).unwrap();
        assert_eq!(r.path, t.base.join("ws/a.txt"));
        assert_eq!(r.display, "a.txt");
        let r = t.roots.resolve("./sub//new/x.txt", Access::Write).unwrap();
        assert_eq!(r.path, t.base.join("ws/sub/new/x.txt"));
        assert_eq!(r.display, "sub/new/x.txt");
        let r = t.roots.resolve("@ro/r.txt", Access::Read).unwrap();
        assert_eq!(r.path, t.base.join("ro/r.txt"));
        assert_eq!(r.display, "@ro/r.txt");
        assert!(t.roots.resolve("", Access::Read).unwrap().is_root());
        assert!(t.roots.resolve("@rw", Access::Read).unwrap().is_root());
    }

    #[test]
    fn rejects_escapes_and_non_relative_forms() {
        let t = tree();
        for bad in [
            "../out/secret.txt",
            "sub/../../out",
            "/etc/passwd",
            "\\windows",
            "~/x",
            "~root",
            "a\0b",
            "@nope/x",
        ] {
            assert!(
                t.roots.resolve(bad, Access::Read).is_err(),
                "accepted {bad:?}"
            );
        }
        #[cfg(windows)]
        for bad in ["C:\\x", "c:x", "file.txt:stream"] {
            let e = t.roots.resolve(bad, Access::Read).unwrap_err();
            assert!(e.contains("drive or stream"), "{bad:?}: {e}");
        }
        #[cfg(not(windows))]
        {
            std::fs::write(t.base.join("ws/log-10:30.txt"), "x").unwrap();
            assert!(
                t.roots.resolve("log-10:30.txt", Access::Read).is_ok(),
                "a colon is an ordinary name character outside Windows"
            );
        }
        let err = t.roots.resolve("/etc/passwd", Access::Read).unwrap_err();
        assert!(!err.contains(&t.base.display().to_string()));
    }

    #[test]
    fn unknown_alias_naming_a_workspace_entry_suggests_its_path() {
        let t = tree();
        // A folder: the rest of the path is kept.
        let e = t
            .roots
            .resolve("@sub/forecast.csv", Access::Read)
            .unwrap_err();
        assert_eq!(
            e,
            "unknown folder `@sub`; granted: @ro, @rw. `sub/` is a folder in the workspace: \
             use `sub/forecast.csv` (no `@`)"
        );
        let e = t.roots.resolve("@sub", Access::Read).unwrap_err();
        assert!(e.ends_with("use `sub` (no `@`)"), "{e}");
        // A file.
        let e = t.roots.resolve("@a.txt", Access::Read).unwrap_err();
        assert_eq!(
            e,
            "unknown folder `@a.txt`; granted: @ro, @rw. `a.txt` is a file in the workspace: \
             use `a.txt` (no `@`)"
        );
        // A missing name: unchanged.
        let e = t.roots.resolve("@nope/x", Access::Read).unwrap_err();
        assert_eq!(e, "unknown folder `@nope`; granted: @ro, @rw");
        let e = t.roots.resolve("@@sub/x", Access::Read).unwrap_err();
        assert_eq!(e, "unknown folder `@@sub`; granted: @ro, @rw");
        // With no folders granted.
        let mut none = t.roots.clone();
        none.folders.clear();
        let e = none.resolve("@sub/x", Access::Write).unwrap_err();
        assert_eq!(
            e,
            "unknown folder `@sub`; no folders are granted. `sub/` is a folder in the \
             workspace: use `sub/x` (no `@`)"
        );
        assert_eq!(
            none.resolve("@nope", Access::Read).unwrap_err(),
            "unknown folder `@nope`; no folders are granted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_hint_never_names_what_a_link_leads_to_outside() {
        let t = tree();
        std::os::unix::fs::symlink(t.base.join("out"), t.base.join("ws/away")).unwrap();
        let e = t
            .roots
            .resolve("@away/secret.txt", Access::Read)
            .unwrap_err();
        assert_eq!(e, "unknown folder `@away`; granted: @ro, @rw");
    }

    #[test]
    fn workspace_hint_only_when_it_keeps_the_whole_path() {
        let t = tree();
        // A file with more path after it: no hint, so a retry can't land on `a.txt`.
        for input in ["@a.txt/output.csv", "@a.txt/x/y"] {
            let e = t.roots.resolve(input, Access::Write).unwrap_err();
            assert_eq!(e, "unknown folder `@a.txt`; granted: @ro, @rw", "{input}");
        }
        // Bare `@` and a name with stray spaces: unchanged.
        let e = t.roots.resolve("@", Access::Read).unwrap_err();
        assert_eq!(e, "unknown folder `@`; granted: @ro, @rw");
        let e = t.roots.resolve("@ sub/x", Access::Read).unwrap_err();
        assert_eq!(e, "unknown folder `@ sub`; granted: @ro, @rw");
    }

    #[test]
    fn a_granted_alias_wins_over_a_workspace_entry_of_the_same_name() {
        let t = tree();
        std::fs::create_dir_all(t.base.join("ws/ro")).unwrap();
        let r = t.roots.resolve("@ro/r.txt", Access::Read).unwrap();
        assert_eq!(r.path, t.base.join("ro/r.txt"));
        assert_eq!(r.display, "@ro/r.txt");
        let r = t.roots.resolve("ro", Access::Read).unwrap();
        assert_eq!(
            r.path,
            t.base.join("ws/ro"),
            "without `@` it's the workspace"
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_hint_skips_entries_that_are_not_files_or_folders() {
        use std::os::unix::ffi::OsStrExt;
        let t = tree();
        let fifo = t.base.join("ws/pipe");
        let raw = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
        let e = t.roots.resolve("@pipe", Access::Read).unwrap_err();
        assert_eq!(e, "unknown folder `@pipe`; granted: @ro, @rw");
    }

    #[test]
    fn writes_need_a_writable_root() {
        let t = tree();
        assert!(t.roots.resolve("@ro/r.txt", Access::Write).is_err());
        assert!(t.roots.resolve("@ro/new.txt", Access::Write).is_err());
        assert!(t.roots.resolve("@rw/new.txt", Access::Write).is_ok());
        assert!(
            t.roots.resolve("", Access::Write).is_err(),
            "the root itself"
        );
    }

    #[test]
    fn git_folders_in_granted_folders_are_not_written() {
        let t = tree();
        std::fs::create_dir_all(t.base.join("rw/.git/hooks")).unwrap();
        for bad in [
            "@rw/.git/config",
            "@rw/.git/hooks/pre-commit",
            "@rw/.git",
            "@rw/sub/.git/config",
            "@rw/.GIT/config",
            "@rw/.Git/HEAD",
            "@rw/.git./config",
            "@rw/.git /config",
            "@rw/GIT~1/config",
            "@rw/.g\u{200C}it/config",
            "@rw/.git\u{FEFF}/config",
        ] {
            let e = t.roots.resolve(bad, Access::Write).unwrap_err();
            assert!(e.contains("git folder"), "{bad:?}: {e}");
        }
        // Reading is fine, and so are names that only look alike.
        assert!(t.roots.resolve("@rw/.git/config", Access::Read).is_ok());
        for fine in [
            "@rw/.github/workflows/ci.yml",
            "@rw/.gitignore",
            "@rw/git/x",
            "@rw/a.git",
        ] {
            assert!(t.roots.resolve(fine, Access::Write).is_ok(), "{fine}");
        }
        // The workspace isn't guarded: a model can set up a repository there.
        assert!(t.roots.resolve(".git/config", Access::Write).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_git_folder_is_not_written_through() {
        let t = tree();
        std::fs::create_dir_all(t.base.join("rw/.git")).unwrap();
        std::os::unix::fs::symlink(t.base.join("rw/.git"), t.base.join("rw/g")).unwrap();
        let e = t.roots.resolve("@rw/g/config", Access::Write).unwrap_err();
        assert!(e.contains("git folder"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_leave_the_root() {
        use std::os::unix::fs::symlink;
        let t = tree();
        let ws = t.base.join("ws");
        symlink(t.base.join("out/secret.txt"), ws.join("file_link")).unwrap();
        symlink(t.base.join("out"), ws.join("dir_link")).unwrap();
        symlink(ws.join("a.txt"), ws.join("inner_link")).unwrap();
        std::fs::create_dir_all(ws.join("mid")).unwrap();
        symlink(t.base.join("out"), ws.join("mid/hop")).unwrap();

        for bad in [
            "file_link",
            "dir_link/secret.txt",
            "dir_link/new.txt",
            "mid/hop/secret.txt",
        ] {
            assert!(t.roots.resolve(bad, Access::Read).is_err(), "read {bad}");
            assert!(t.roots.resolve(bad, Access::Write).is_err(), "write {bad}");
        }
        let inner = t.roots.resolve("inner_link", Access::Read).unwrap();
        assert_eq!(inner.path, ws.join("a.txt"), "internal links still work");
        assert!(
            t.roots.resolve("inner_link", Access::Write).is_err(),
            "no writing through a symlink"
        );
        let opened = open_read(&inner);
        assert!(opened.is_ok());
    }

    #[test]
    fn open_read_reports_missing_and_directories_relatively() {
        let t = tree();
        let r = t.roots.resolve("nope.txt", Access::Read).unwrap();
        assert_eq!(open_read(&r).unwrap_err(), "`nope.txt` doesn't exist");
        let r = t.roots.resolve("sub", Access::Read).unwrap();
        assert!(open_read(&r).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn fifos_are_rejected_without_blocking_on_a_writer() {
        use std::os::unix::ffi::OsStrExt;
        let t = tree();
        let fifo = t.base.join("ws/input.fifo");
        let raw = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
        let r = t.roots.resolve("input.fifo", Access::Read).unwrap();
        let err = open_read(&r).unwrap_err();
        assert!(err.contains("is not a file"), "{err}");
    }
}
