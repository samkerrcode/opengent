//! Per-chat workspaces: `<data root>/workspaces/<chat id>/`, owner-only, with the chat's
//! attachments copied into `inputs/`. Created on the first native tool call of a run and
//! deleted with the chat.
//!
//! A workspace is represented by `Workspace`, not just a path: creation validates each
//! directory as a real direct child of the trusted workspaces directory before changing
//! permissions, attachment copies use only that validated object, and removal validates or
//! unlinks the same direct child. Directory links (including Windows reparse points) are
//! never chmodded, copied through, or recursively removed as if they were workspaces.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::NativeTools;
use crate::config::{create_private_dir, is_link_or_reparse};
use crate::domain::ChatId;
use crate::storage::{AttachmentMeta, AttachmentStore};
use crate::{Error, Result};

/// Folder inside the workspace that holds copies of the chat's attachments.
pub(crate) const INPUTS_DIR: &str = "inputs";
/// `HOME` of `run_command` processes.
pub(crate) const HOME_DIR: &str = ".home";
/// The temporary directory of `run_command` processes.
pub(crate) const TMP_DIR: &str = ".tmp";
const MAX_NAME_CHARS: usize = 120;
const MAX_SUFFIX: u32 = 100;

/// A validated workspace directory. The paths are private so new filesystem operations are
/// added here, at the containment boundary, rather than improvised by callers.
pub(crate) struct Workspace {
    path: PathBuf,
    inputs: PathBuf,
}

impl Workspace {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Copies each attachment into `inputs/` once: a file with the same name and content is
    /// kept, a different file with that name gets a ` (2)` suffix. Failures are logged and
    /// skipped; the tools still work without the copy.
    pub(crate) fn copy_inputs(
        &self,
        inputs: &[AttachmentMeta],
        store: &AttachmentStore,
        cancel: &CancellationToken,
    ) {
        for meta in inputs {
            if cancel.is_cancelled() {
                return;
            }
            let name = safe_name(&meta.name);
            for n in 1..=MAX_SUFFIX {
                let dest = self.inputs.join(numbered(&name, n));
                if std::fs::symlink_metadata(&dest).is_err() {
                    if let Err(e) = store.copy_original(meta, &dest) {
                        tracing::warn!(error = %e, "couldn't copy an attachment into the workspace");
                    }
                    break;
                }
                if same_content(&dest, meta) {
                    break;
                }
            }
        }
    }
}

fn link_error() -> Error {
    Error::InvalidInput("the workspace directory is a filesystem link".into())
}

fn validate_existing_dir(path: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if is_link_or_reparse(&meta) {
        return Err(link_error());
    }
    if !meta.is_dir() {
        return Err(Error::InvalidInput(
            "the workspace path is not a directory".into(),
        ));
    }
    Ok(())
}

/// Creates or validates `path` as a real direct child of `parent`, then makes it private.
/// Creating exactly one level matters: no intermediate component supplied by this function
/// can be a directory link, and a pre-existing final link is rejected before chmod.
fn ensure_child_dir(parent: &Path, path: &Path) -> Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_link_or_reparse(&meta) {
                return Err(link_error());
            }
            if !meta.is_dir() {
                return Err(Error::InvalidInput(
                    "the workspace path is not a directory".into(),
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(path)?;
        }
        Err(e) => return Err(e.into()),
    }
    let canonical = std::fs::canonicalize(path)?;
    let parent = std::fs::canonicalize(parent)?;
    if canonical.parent() != Some(parent.as_path()) {
        return Err(Error::InvalidInput(
            "the workspace directory escaped its workspaces root".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&canonical, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(canonical)
}

/// `run_command`'s private `HOME` and temporary folders inside a workspace: created (or
/// validated as real directories, never links) and owner-only. `workspace` is the run's
/// canonical workspace root, which the caller holds the lifecycle lock for.
pub(super) fn command_dirs(workspace: &Path) -> Result<(PathBuf, PathBuf)> {
    Ok((
        ensure_child_dir(workspace, &workspace.join(HOME_DIR))?,
        ensure_child_dir(workspace, &workspace.join(TMP_DIR))?,
    ))
}

pub(super) fn ensure(native: &NativeTools, chat_id: ChatId) -> Result<Workspace> {
    let base = native.workspaces_dir();
    // The root itself is part of the boundary too: a pre-existing link here must not be
    // trusted merely because data-root creation succeeded earlier in process lifetime.
    create_private_dir(base)?;
    validate_existing_dir(base)?;
    let dir = ensure_child_dir(base, &native.workspace_path(chat_id))?;
    let inputs = ensure_child_dir(&dir, &dir.join(INPUTS_DIR))?;
    Ok(Workspace { path: dir, inputs })
}

fn remove_link(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // Windows uses the directory-removal syscall for directory symlinks and junctions,
        // and the file-removal syscall for file symlinks. Neither removes the target.
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(path)
    }
}

/// Removes the direct child after validating what it is. A link is unlinked itself; only a
/// real directory whose canonical parent is the trusted workspaces root is recursively
/// removed (`remove_dir_all` does not follow links inside the tree).
fn remove_unlocked(native: &NativeTools, chat_id: ChatId) {
    let dir = native.workspace_path(chat_id);
    let meta = match std::fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!(chat = %chat_id, error = %e, "couldn't inspect a chat workspace");
            return;
        }
    };
    let result = if is_link_or_reparse(&meta) {
        remove_link(&dir)
    } else if !meta.is_dir() {
        std::fs::remove_file(&dir)
    } else {
        let trusted = std::fs::canonicalize(native.workspaces_dir());
        let canonical = std::fs::canonicalize(&dir);
        match (trusted, canonical) {
            (Ok(base), Ok(path)) if path.parent() == Some(base.as_path()) => {
                std::fs::remove_dir_all(&path)
            }
            _ => {
                tracing::warn!(chat = %chat_id, "refusing to remove a workspace outside the workspaces root");
                return;
            }
        }
    };
    if let Err(e) = result {
        tracing::warn!(chat = %chat_id, error = %e, "couldn't remove a chat workspace");
    }
}

pub(super) fn remove(native: &NativeTools, chat_id: ChatId) {
    let lock = native.workspace_lock(chat_id);
    {
        let _write = lock.write().expect("workspace lock poisoned");
        remove_unlocked(native, chat_id);
    }
    drop(lock);
    native.release_workspace_lock(chat_id);
}

pub(super) fn prune_orphans(native: &NativeTools, live: &HashSet<ChatId>) {
    let Ok(entries) = std::fs::read_dir(native.workspaces_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(id) = name.parse::<ChatId>() else {
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if id.to_string() != name || !(kind.is_dir() || kind.is_symlink()) || live.contains(&id) {
            continue;
        }
        remove(native, id);
        tracing::info!(chat = %id, "removed the workspace of a deleted chat");
    }
}

/// A file name safe on every platform, derived from an attachment's display name.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed: String = cleaned
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    if trimmed.is_empty() {
        "attachment".into()
    } else {
        trimmed
    }
}

/// `name (n).ext` for the nth copy.
fn numbered(name: &str, n: u32) -> String {
    if n == 1 {
        return name.to_owned();
    }
    match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => format!("{} ({n}){}", &name[..i], &name[i..]),
        None => format!("{name} ({n})"),
    }
}

fn same_content(path: &Path, meta: &AttachmentMeta) -> bool {
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !m.is_file() || m.len() != meta.size_bytes as u64 {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    digest == meta.sha256
}

#[cfg(test)]
mod tests {
    use super::super::test_support::fixture;
    use super::*;
    use crate::storage::Db;

    #[test]
    fn names_are_sanitized_and_numbered() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\x\\a:b?.txt"), "a_b_.txt");
        assert_eq!(safe_name(" .. "), "attachment");
        assert_eq!(numbered("report.pdf", 2), "report (2).pdf");
        assert_eq!(numbered(".env", 3), ".env (3)");
        assert_eq!(numbered("notes", 1), "notes");
    }

    #[test]
    fn workspace_is_created_filled_removed_and_pruned() {
        let f = fixture();
        let chat = ChatId::new();
        let ws_path = f.native.ensure_workspace(chat).unwrap();
        assert!(ws_path.join(INPUTS_DIR).is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&ws_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        let store = std::sync::Arc::new(AttachmentStore::new(f.root.attachments_dir()));
        let db = Db::open(&f.root.database_path()).unwrap();
        let src = f.tmp.join("data.csv");
        std::fs::write(&src, "a,b\n1,2\n").unwrap();
        let (s, p) = (store.clone(), src.clone());
        let meta = db.call_blocking(move |c| s.import_file(c, &p)).unwrap();
        let lock = f.native.workspace_lock(chat);
        let _read = lock.read().unwrap();
        let ws = f.native.open_workspace(chat).unwrap();
        let cancel = CancellationToken::new();
        ws.copy_inputs(std::slice::from_ref(&meta), &store, &cancel);
        ws.copy_inputs(std::slice::from_ref(&meta), &store, &cancel);
        assert_eq!(
            std::fs::read_to_string(ws_path.join("inputs/data.csv")).unwrap(),
            "a,b\n1,2\n"
        );
        assert!(!ws_path.join("inputs/data (2).csv").exists(), "copied once");
        std::fs::write(ws_path.join("inputs/data.csv"), "edited").unwrap();
        ws.copy_inputs(std::slice::from_ref(&meta), &store, &cancel);
        assert!(
            ws_path.join("inputs/data (2).csv").exists(),
            "an edited copy is kept"
        );
        drop(_read);

        let other = ChatId::new();
        f.native.ensure_workspace(other).unwrap();
        let stray = f.native.workspaces_dir().join("not-a-chat");
        std::fs::create_dir_all(&stray).unwrap();
        f.native.prune_orphans(&HashSet::from([chat]));
        assert!(ws_path.is_dir(), "live chat kept");
        assert!(!f.native.workspace_path(other).exists(), "orphan removed");
        assert!(stray.is_dir(), "non-chat directories are left alone");

        f.native.remove_workspace(chat);
        assert!(!ws_path.exists());
        f.native.remove_workspace(chat);
    }

    #[test]
    fn workspace_removal_waits_for_outstanding_filesystem_work() {
        let f = fixture();
        let chat = ChatId::new();
        let ws = f.native.ensure_workspace(chat).unwrap();
        let lock = f.native.workspace_lock(chat);
        let read = lock.read().unwrap();
        std::thread::scope(|scope| {
            let remover = scope.spawn(|| f.native.remove_workspace(chat));
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(ws.is_dir(), "cleanup waited for the workspace read lock");
            drop(read);
            remover.join().unwrap();
        });
        assert!(!ws.exists());
    }

    #[test]
    fn workspace_lock_entries_are_released_when_idle() {
        let f = fixture();
        let chat = ChatId::new();
        let locks = || f.native.workspace_locks.lock().unwrap().len();
        f.native.ensure_workspace(chat).unwrap();
        assert_eq!(locks(), 0, "no entry kept after the workspace is made");
        let held = f.native.workspace_lock(chat);
        f.native.release_workspace_lock(chat);
        assert_eq!(locks(), 1, "a held lock is kept");
        drop(held);
        f.native.remove_workspace(chat);
        f.native.remove_workspace(ChatId::new());
        assert_eq!(locks(), 0, "removal drops its entries");
    }

    #[cfg(unix)]
    #[test]
    fn preexisting_workspace_links_are_rejected_and_never_chmodded() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let f = fixture();
        let outside = f.tmp.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();

        let chat = ChatId::new();
        symlink(&outside, f.native.workspace_path(chat)).unwrap();
        assert!(f.native.ensure_workspace(chat).is_err());
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "the outside directory was not chmodded");
        assert!(
            !outside.join(INPUTS_DIR).exists(),
            "no inputs were made outside"
        );

        f.native.remove_workspace(chat);
        assert!(
            outside.is_dir(),
            "unlinking a workspace link leaves its target alone"
        );
        assert!(
            !f.native.workspace_path(chat).exists(),
            "the link itself is gone"
        );
    }

    #[cfg(unix)]
    #[test]
    fn preexisting_inputs_links_are_rejected_before_copying() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let f = fixture();
        let outside = f.tmp.join("outside-inputs");
        std::fs::create_dir(&outside).unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        let chat = ChatId::new();
        let ws = f.native.workspace_path(chat);
        std::fs::create_dir(&ws).unwrap();
        symlink(&outside, ws.join(INPUTS_DIR)).unwrap();

        assert!(f.native.ensure_workspace(chat).is_err());
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn removing_a_workspace_does_not_follow_links_inside_it() {
        use std::os::unix::fs::symlink;
        let f = fixture();
        let outside = f.tmp.join("outside-remove");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), "keep").unwrap();
        let chat = ChatId::new();
        let ws = f.native.ensure_workspace(chat).unwrap();
        symlink(&outside, ws.join("linked-outside")).unwrap();

        f.native.remove_workspace(chat);
        assert!(!ws.exists());
        assert_eq!(
            std::fs::read_to_string(outside.join("keep.txt")).unwrap(),
            "keep"
        );
    }
}
