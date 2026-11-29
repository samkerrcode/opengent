use std::path::{Path, PathBuf};

use crate::{config::product, Error, Result};

/// The application data root (default `~/<data_dir_name>`), created with private permissions.
#[derive(Debug, Clone)]
pub struct DataRoot {
    path: PathBuf,
}

impl DataRoot {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn attachments_dir(&self) -> PathBuf {
        self.path.join("attachments")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.path.join("cache")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.path.join("logs")
    }

    /// Per-chat native tool workspaces (`workspaces/<chat id>/`).
    pub fn workspaces_dir(&self) -> PathBuf {
        self.path.join("workspaces")
    }

    pub fn database_path(&self) -> PathBuf {
        self.path.join("data.sqlite3")
    }

    /// Every process using this data root holds a lock on this file (see `ProcessLock`).
    pub fn lock_path(&self) -> PathBuf {
        self.path.join("process.lock")
    }
}

/// Name of the environment variable that overrides the data root, derived from the product slug
/// (e.g. `OPENGENT_DATA_DIR`). Intended for portable installs and tests.
pub fn data_dir_env_var() -> String {
    format!(
        "{}_DATA_DIR",
        product().slug.to_ascii_uppercase().replace('-', "_")
    )
}

/// Name of the environment variable holding a host's tracing filter (e.g. `OPENGENT_LOG`),
/// derived from the product slug like `data_dir_env_var`. Every host reads the same one.
pub fn log_env_var() -> String {
    format!(
        "{}_LOG",
        product().slug.to_ascii_uppercase().replace('-', "_")
    )
}

/// Resolves and creates the data root. `override_path` wins, then the env var, then home.
pub fn resolve_data_root(override_path: Option<&Path>) -> Result<DataRoot> {
    let path = match override_path {
        Some(p) => p.to_path_buf(),
        None => match std::env::var_os(data_dir_env_var()) {
            Some(p) if !p.is_empty() => PathBuf::from(p),
            _ => dirs::home_dir()
                .ok_or_else(|| Error::Io("could not determine the user home directory".into()))?
                .join(product().data_dir_name),
        },
    };
    create_private_dir(&path)?;
    for sub in ["attachments", "cache", "logs", "workspaces"] {
        create_private_dir(&path.join(sub))?;
    }
    Ok(DataRoot { path })
}

/// Whether `meta` is a filesystem object that redirects elsewhere. Windows directory
/// junctions are reparse points and need not report as symlinks, so check both spellings.
pub(crate) fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Creates a private directory, rejecting a final directory link before creating through
/// it or changing its permissions. Only missing parents use `create_dir_all`; the final
/// component is created exactly once and then validated with `symlink_metadata`.
pub(crate) fn create_private_dir(path: &Path) -> Result<()> {
    if let Err(e) = std::fs::symlink_metadata(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(e.into());
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::create_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let meta = std::fs::symlink_metadata(path)?;
    if is_link_or_reparse(&meta) {
        return Err(Error::InvalidInput(
            "a private data directory is a filesystem link".into(),
        ));
    }
    if !meta.is_dir() {
        return Err(Error::InvalidInput(
            "a private data path is not a directory".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes the file owner-only on unix: non-secret config values can still be sensitive.
#[cfg(unix)]
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_path_is_used_and_subdirs_created() {
        let tmp =
            std::env::temp_dir().join(format!("{}-test-{}", product().slug, uuid::Uuid::new_v4()));
        let root = resolve_data_root(Some(&tmp)).unwrap();
        assert_eq!(root.path(), tmp);
        assert!(root.attachments_dir().is_dir());
        assert!(root.cache_dir().is_dir());
        assert!(root.logs_dir().is_dir());
        assert!(root.workspaces_dir().is_dir());
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_rejects_a_preexisting_link_before_chmod() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = std::env::temp_dir().join(format!(
            "{}-link-test-{}",
            product().slug,
            uuid::Uuid::new_v4()
        ));
        let outside = tmp.join("outside");
        let linked = tmp.join("linked");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside, &linked).unwrap();
        assert!(create_private_dir(&linked).is_err());
        assert_eq!(
            std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let missing_target = tmp.join("missing-target");
        let dangling = tmp.join("dangling");
        symlink(&missing_target, &dangling).unwrap();
        assert!(create_private_dir(&dangling).is_err());
        assert!(
            !missing_target.exists(),
            "the target was not created through the link"
        );
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn env_var_name_derives_from_slug() {
        assert_eq!(
            data_dir_env_var(),
            format!("{}_DATA_DIR", product().slug.to_ascii_uppercase())
        );
    }
}
