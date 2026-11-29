//! Which folders may be granted to native tools, and their aliases.

use std::path::{Path, PathBuf};

use super::{NativeFolder, NativeTools};
use crate::{Error, Result};

/// Granted folders per chat or agent.
pub const MAX_FOLDERS: usize = 16;
const MAX_ALIAS: usize = 32;

fn invalid(msg: &str) -> Error {
    Error::InvalidInput(msg.into())
}

/// The checks that must hold for a granted folder at grant time and at every run start.
/// Returns the canonical path.
pub(super) fn check(native: &NativeTools, path: &Path) -> Result<PathBuf> {
    let canon = std::fs::canonicalize(path)
        .map_err(|_| invalid("the folder doesn't exist or can't be read"))?;
    if !std::fs::metadata(&canon).is_ok_and(|m| m.is_dir()) {
        return Err(invalid("only folders can be granted"));
    }
    if canon.parent().is_none() {
        return Err(invalid(
            "a whole drive or the file system root can't be granted",
        ));
    }
    if let Some(home) = &native.home {
        if home.starts_with(&canon) {
            return Err(invalid(
                "your home folder (or a folder containing it) can't be granted — pick a project folder inside it",
            ));
        }
    }
    if canon.starts_with(&native.data_root) || native.data_root.starts_with(&canon) {
        return Err(invalid(
            "the app's data folder (or a folder containing it) can't be granted",
        ));
    }
    Ok(canon)
}

/// Validates a newly picked folder against `existing` and gives it a unique alias.
pub(super) fn validate_grant(
    native: &NativeTools,
    path: &Path,
    existing: &[NativeFolder],
) -> Result<NativeFolder> {
    if existing.len() >= MAX_FOLDERS {
        return Err(Error::InvalidInput(format!(
            "at most {MAX_FOLDERS} folders can be granted"
        )));
    }
    let canon = check(native, path)?;
    let display = canon.display().to_string();
    if existing.iter().any(|f| f.path == display) {
        return Err(invalid("that folder is already granted"));
    }
    Ok(NativeFolder {
        name: unique_alias(&canon, existing),
        path: display,
        writable: false,
    })
}

/// Re-checks a stored folder at run start: it must still pass `check` and still be the
/// same canonical path (a component replaced by a symlink changes it).
pub(super) fn revalidate(native: &NativeTools, folder: &NativeFolder) -> Result<PathBuf> {
    let canon = check(native, Path::new(&folder.path))?;
    if canon.display().to_string() != folder.path {
        return Err(invalid("the folder was moved or replaced"));
    }
    Ok(canon)
}

/// The basename reduced to `[A-Za-z0-9._-]`, at most `MAX_ALIAS` chars, made unique with
/// a `-2`, `-3`… suffix.
fn unique_alias(path: &Path, existing: &[NativeFolder]) -> String {
    let raw = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut base: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches(|c| c == '_' || c == '.')
        .chars()
        .take(MAX_ALIAS)
        .collect();
    if base.is_empty() {
        base = "folder".into();
    }
    let taken = |name: &str| existing.iter().any(|f| f.name.eq_ignore_ascii_case(name));
    let mut candidate = base.clone();
    let mut n = 2;
    while taken(&candidate) {
        let suffix = format!("-{n}");
        let keep: String = base.chars().take(MAX_ALIAS - suffix.len()).collect();
        candidate = format!("{keep}{suffix}");
        n += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::super::test_support::fixture;
    use super::*;

    #[test]
    fn grants_a_project_folder_with_a_sanitized_unique_alias() {
        let f = fixture();
        let dir = f.tmp.join("My Project!");
        std::fs::create_dir_all(&dir).unwrap();
        let first = f.native.validate_grant(&dir, &[]).unwrap();
        assert_eq!(first.name, "My_Project");
        assert!(!first.writable);
        assert_eq!(
            first.path,
            std::fs::canonicalize(&dir).unwrap().display().to_string()
        );
        assert!(
            f.native
                .validate_grant(&dir, std::slice::from_ref(&first))
                .is_err(),
            "duplicate"
        );
        let other = f.tmp.join("x").join("My Project!");
        std::fs::create_dir_all(&other).unwrap();
        let second = f.native.validate_grant(&other, &[first]).unwrap();
        assert_eq!(second.name, "My_Project-2");
        let long = f.tmp.join("a".repeat(60));
        std::fs::create_dir_all(&long).unwrap();
        assert_eq!(f.native.validate_grant(&long, &[]).unwrap().name.len(), 32);
    }

    #[test]
    fn rejects_root_home_data_root_and_their_relatives() {
        let f = fixture();
        let root = if cfg!(windows) {
            PathBuf::from("C:\\")
        } else {
            PathBuf::from("/")
        };
        assert!(f.native.validate_grant(&root, &[]).is_err(), "fs root");
        if let Some(home) = dirs::home_dir() {
            assert!(f.native.validate_grant(&home, &[]).is_err(), "home");
            if let Some(parent) = home.parent() {
                assert!(f.native.validate_grant(parent, &[]).is_err(), "above home");
            }
        }
        let data = f.root.path().to_path_buf();
        assert!(f.native.validate_grant(&data, &[]).is_err(), "data root");
        assert!(
            f.native
                .validate_grant(&f.root.attachments_dir(), &[])
                .is_err(),
            "inside the data root"
        );
        assert!(
            f.native.validate_grant(&f.tmp, &[]).is_err(),
            "above the data root"
        );
        let file = f.tmp.join("file.txt");
        std::fs::write(&file, "x").unwrap();
        assert!(f.native.validate_grant(&file, &[]).is_err(), "a file");
        assert!(f
            .native
            .validate_grant(&f.tmp.join("missing"), &[])
            .is_err());
    }

    #[test]
    fn caps_folders_per_scope() {
        let f = fixture();
        let dir = f.tmp.join("p");
        std::fs::create_dir_all(&dir).unwrap();
        let existing: Vec<_> = (0..MAX_FOLDERS)
            .map(|i| NativeFolder {
                name: format!("f{i}"),
                path: format!("/nowhere/{i}"),
                writable: false,
            })
            .collect();
        assert!(f.native.validate_grant(&dir, &existing).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn revalidation_drops_a_folder_replaced_by_a_symlink() {
        let f = fixture();
        let dir = f.tmp.join("proj");
        std::fs::create_dir_all(&dir).unwrap();
        let folder = f.native.validate_grant(&dir, &[]).unwrap();
        assert!(revalidate(&f.native, &folder).is_ok());
        let elsewhere = f.tmp.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
        assert!(revalidate(&f.native, &folder).is_err());
        std::fs::remove_file(&dir).unwrap();
        assert!(revalidate(&f.native, &folder).is_err(), "gone");
    }
}
