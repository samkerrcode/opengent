//! Python installed only for this user (#147). It lives under the user's `AppData`, which a
//! command can't read, so each command is granted the installs found there, read-only, and
//! gets the newest one at the end of its `PATH`: a Python the user's own `PATH` leads to
//! first still wins, and entries the sandbox hides (the Microsoft Store's `python` alias)
//! are passed over.
//!
//! Only python.org's own folders are looked at, by the names its two installers give them.
//! A Store Python can't be offered: Windows doesn't start packaged apps in a BaseContainer.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use super::{plain, SandboxPolicy};

/// Under the user's local `AppData`: where the full installer (up to Python 3.15) and the
/// Python install manager put each version's folder.
const HOMES: &[&[&str]] = &[&["Programs", "Python"], &["Python"]];

/// The folders that hold this user's Python installs, whether or not they exist.
pub(crate) fn homes() -> Vec<PathBuf> {
    let Some(local) = dirs::data_local_dir() else {
        return Vec::new();
    };
    HOMES
        .iter()
        .map(|parts| local.join(parts.iter().collect::<PathBuf>()))
        .collect()
}

/// Lets a command run this user's Python: see the module doc.
pub(super) fn offer(env: &mut BTreeMap<OsString, OsString>, policy: &mut SandboxPolicy) {
    if let Some(local) = dirs::data_local_dir() {
        grant(&installs(&local), env, policy);
    }
}

/// The installs under `local`, newest first, as canonical paths. Only real folders: one
/// reached through a link could be any folder of the user's.
fn installs(local: &Path) -> Vec<PathBuf> {
    let Ok(local) = std::fs::canonicalize(local) else {
        return Vec::new();
    };
    let mut found: Vec<((u32, u8), PathBuf)> = Vec::new();
    for parts in HOMES {
        let home = local.join(parts.iter().collect::<PathBuf>());
        let Ok(entries) = std::fs::read_dir(&home) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(version) = entry.file_name().to_str().and_then(version) else {
                continue;
            };
            let path = entry.path();
            match std::fs::canonicalize(&path) {
                Ok(real) if same(&real, &path) && real.join("python.exe").is_file() => {
                    found.push((version, real));
                }
                _ => {}
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, path)| path).collect()
}

/// Whether two paths are the same but for ASCII case (`HOMES`' spelling and the disk's).
fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// The minor version of the Python 3 an install folder's name stands for, and how much its
/// build is preferred: `Python312`, `Python312-32`, `Python312-arm64` (full installer) and
/// `pythoncore-3.14-64` (install manager). None for any other name, free-threaded builds
/// (`pythoncore-3.14t-64`) included.
fn version(name: &str) -> Option<(u32, u8)> {
    let name = name.to_ascii_lowercase();
    let rest = name
        .strip_prefix("pythoncore-3.")
        .or_else(|| name.strip_prefix("python3"))?;
    let (minor, build) = rest.split_once('-').unwrap_or((rest, "64"));
    if minor.is_empty() || !minor.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let build = match build {
        // Only on an ARM computer, where the others are emulated.
        "arm64" => 2,
        "64" => 1,
        "32" => 0,
        _ => return None,
    };
    Some((minor.parse().ok()?, build))
}

/// Adds `installs` (newest first) to what `policy` lets the command read, and the first one,
/// with its scripts (`pip`), to the end of `PATH`.
fn grant(installs: &[PathBuf], env: &mut BTreeMap<OsString, OsString>, policy: &mut SandboxPolicy) {
    let Some(newest) = installs.first() else {
        return;
    };
    for install in installs {
        // Inside a read-write grant, a read-only one would take the user's grant back.
        let writable = |w: &PathBuf| plain(install).starts_with(plain(w));
        if !policy.read_write.iter().any(writable) {
            policy.read.push(install.clone());
        }
    }
    let newest = plain(newest);
    // Fails only for a path with a quote in it, which Windows doesn't allow.
    let Ok(added) = std::env::join_paths([newest.join("Scripts"), newest]) else {
        return;
    };
    let path = env.entry("PATH".into()).or_default();
    if !path.is_empty() {
        path.push(OsStr::new(";"));
    }
    path.push(added);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder standing in for the local `AppData`, removed when dropped.
    struct Local(PathBuf);

    impl Local {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("opengent-python-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(std::fs::canonicalize(dir).unwrap())
        }

        fn install(&self, rel: &str) -> PathBuf {
            let dir = self.0.join(rel);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("python.exe"), "").unwrap();
            dir
        }
    }

    impl Drop for Local {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .args([plain(link), plain(target)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    fn policy(read_write: &[PathBuf]) -> SandboxPolicy {
        SandboxPolicy::for_run(
            Path::new(r"C:\ws"),
            read_write.iter().map(|p| (p.clone(), true)),
            vec![],
        )
    }

    #[test]
    fn install_folders_are_known_by_name() {
        for (name, want) in [
            ("Python39", Some((9, 1))),
            ("Python312", Some((12, 1))),
            ("python312-32", Some((12, 0))),
            ("Python313-arm64", Some((13, 2))),
            ("pythoncore-3.14-64", Some((14, 1))),
            ("pythoncore-3.14-arm64", Some((14, 2))),
            ("pythoncore-3.14t-64", None),
            ("pythonembed-3.14-64", None),
            ("Python3", None),
            ("Python27", None),
            ("Python312-old", None),
            ("Python312 backup", None),
            ("Launcher", None),
            ("bin", None),
        ] {
            assert_eq!(version(name), want, "{name}");
        }
    }

    #[test]
    fn both_installers_folders_are_found_newest_first() {
        let local = Local::new();
        assert!(installs(&local.0).is_empty());
        let old = local.install(r"Programs\Python\Python39");
        let small = local.install(r"Programs\Python\Python312-32");
        let full = local.install(r"Programs\Python\Python312");
        let managed = local.install(r"Python\pythoncore-3.14-64");
        local.install(r"Programs\Python\Launcher");
        local.install(r"Python\bin");
        // Uninstalled: the folder is left, with the user's packages.
        std::fs::create_dir_all(local.0.join(r"Programs\Python\Python313\Lib")).unwrap();
        assert_eq!(installs(&local.0), [managed, full, small, old]);
    }

    #[test]
    fn an_install_reached_through_a_link_is_left_out() {
        let local = Local::new();
        let elsewhere = local.install("private");
        let real = local.install(r"Programs\Python\Python39");
        junction(&local.0.join(r"Programs\Python\Python312"), &elsewhere);
        assert_eq!(installs(&local.0), [real]);
        // The folder above the installs a link.
        let target = local.install(r"other\pythoncore-3.14-64");
        junction(&local.0.join("Python"), target.parent().unwrap());
        assert_eq!(installs(&local.0).len(), 1);
    }

    #[test]
    fn installs_are_read_only_and_the_newest_ends_the_path() {
        let (new, old) = (
            PathBuf::from(r"\\?\C:\u\Python312"),
            PathBuf::from(r"C:\u\Python39"),
        );
        let mut env = BTreeMap::from([("PATH".into(), r"C:\Windows;C:\Tools".into())]);
        let mut p = policy(&[]);
        let before = p.clone();
        grant(&[], &mut env, &mut p);
        assert_eq!((&p, env.len()), (&before, 1));
        assert_eq!(env[OsStr::new("PATH")], r"C:\Windows;C:\Tools");

        grant(&[new.clone(), old.clone()], &mut env, &mut p);
        assert_eq!(p.read, [new.clone(), old]);
        assert_eq!(p.read_write, before.read_write);
        assert_eq!(
            env[OsStr::new("PATH")],
            r"C:\Windows;C:\Tools;C:\u\Python312\Scripts;C:\u\Python312"
        );

        // No `PATH` to add to.
        let mut env = BTreeMap::new();
        grant(&[new], &mut env, &mut policy(&[]));
        assert_eq!(
            env[OsStr::new("PATH")],
            r"C:\u\Python312\Scripts;C:\u\Python312"
        );
    }

    #[test]
    fn an_install_in_a_read_write_folder_stays_writable() {
        let install = PathBuf::from(r"C:\u\Python312");
        let mut env = BTreeMap::new();
        let mut p = policy(&[r"\\?\C:\u".into()]);
        grant(&[install], &mut env, &mut p);
        assert!(p.read.is_empty(), "{:?}", p.read);
        assert!(!env.is_empty(), "still on PATH");
    }
}
