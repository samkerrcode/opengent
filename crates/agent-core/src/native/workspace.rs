//! Per-chat workspaces: `<data root>/workspaces/<chat id>/`, owner-only, with the chat's
//! attachments copied into `inputs/`. Created on the first native tool call of a run and
//! deleted with the chat.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::NativeTools;
use crate::config::create_private_dir;
use crate::domain::ChatId;
use crate::storage::{AttachmentMeta, AttachmentStore};
use crate::Result;

/// Folder inside the workspace that holds copies of the chat's attachments.
pub(crate) const INPUTS_DIR: &str = "inputs";
const MAX_NAME_CHARS: usize = 120;
const MAX_SUFFIX: u32 = 100;

pub(super) fn ensure(native: &NativeTools, chat_id: ChatId) -> Result<PathBuf> {
    let dir = native.workspace_path(chat_id);
    create_private_dir(&dir)?;
    create_private_dir(&dir.join(INPUTS_DIR))?;
    Ok(std::fs::canonicalize(&dir)?)
}

pub(super) fn remove(native: &NativeTools, chat_id: ChatId) {
    let dir = native.workspace_path(chat_id);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(chat = %chat_id, error = %e, "couldn't remove a chat workspace"),
    }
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
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if id.to_string() != name || !is_dir || live.contains(&id) {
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

/// Copies each attachment into `inputs/` once: a file with the same name and content is
/// kept, a different file with that name gets a ` (2)` suffix. Failures are logged and
/// skipped; the tools still work without the copy.
pub(crate) fn copy_inputs(workspace: &Path, inputs: &[AttachmentMeta], store: &AttachmentStore) {
    let dir = workspace.join(INPUTS_DIR);
    for meta in inputs {
        let name = safe_name(&meta.name);
        for n in 1..=MAX_SUFFIX {
            let dest = dir.join(numbered(&name, n));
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
        let ws = f.native.ensure_workspace(chat).unwrap();
        assert!(ws.join(INPUTS_DIR).is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&ws).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        let store = std::sync::Arc::new(AttachmentStore::new(f.root.attachments_dir()));
        let db = Db::open(&f.root.database_path()).unwrap();
        let src = f.tmp.join("data.csv");
        std::fs::write(&src, "a,b\n1,2\n").unwrap();
        let (s, p) = (store.clone(), src.clone());
        let meta = db.call_blocking(move |c| s.import_file(c, &p)).unwrap();
        copy_inputs(&ws, std::slice::from_ref(&meta), &store);
        copy_inputs(&ws, std::slice::from_ref(&meta), &store);
        assert_eq!(
            std::fs::read_to_string(ws.join("inputs/data.csv")).unwrap(),
            "a,b\n1,2\n"
        );
        assert!(!ws.join("inputs/data (2).csv").exists(), "copied once");
        std::fs::write(ws.join("inputs/data.csv"), "edited").unwrap();
        copy_inputs(&ws, std::slice::from_ref(&meta), &store);
        assert!(
            ws.join("inputs/data (2).csv").exists(),
            "an edited copy is kept"
        );

        let other = ChatId::new();
        f.native.ensure_workspace(other).unwrap();
        let stray = f.native.workspaces_dir().join("not-a-chat");
        std::fs::create_dir_all(&stray).unwrap();
        f.native.prune_orphans(&HashSet::from([chat]));
        assert!(ws.is_dir(), "live chat kept");
        assert!(!f.native.workspace_path(other).exists(), "orphan removed");
        assert!(stray.is_dir(), "non-chat directories are left alone");

        f.native.remove_workspace(chat);
        assert!(!ws.exists());
        f.native.remove_workspace(chat);
    }
}
