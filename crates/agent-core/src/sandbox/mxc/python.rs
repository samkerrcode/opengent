//! Python installed only for this user (#147). It lives under the user's `AppData`, which a
//! command can't read, so each command may read the installs found there and gets the newest
//! one at the end of its `PATH`: a Python the user's own `PATH` leads to first still wins,
//! and entries the sandbox hides (the Microsoft Store's `python` alias) are passed over.
//! All of them, not only the newest: a virtual environment runs the one it was made with.
//!
//! They're [`Nested`] grants: everything beside them in `AppData` stays hidden, names
//! included. pip's settings for an install (`pip.ini`) can hold a package index's password
//! and stay unreadable; pip ignores a settings file it can't open.
//!
//! Only python.org's own folders are looked at, by the names its two installers give them.
//! A Python that is itself a Store package can't be offered: Windows doesn't start packaged
//! apps in a BaseContainer. The install manager is one too, but what it installs isn't.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{plain, CommandPython, Nested, Network, SandboxPolicy, SYSTEM_READ};

/// Under the user's local `AppData`: where the full installer (up to Python 3.15) and the
/// Python install manager put each version's folder.
const HOMES: &[&[&str]] = &[&["Programs", "Python"], &["Python"]];

/// The user's local `AppData`; in tests, a folder standing in for it if one is set.
fn local() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = std::env::var_os("OPENGENT_TEST_LOCAL_APPDATA") {
        return Some(dir.into());
    }
    dirs::data_local_dir()
}

/// The folders that hold this user's Python installs, whether or not they exist.
pub(crate) fn homes() -> Vec<PathBuf> {
    let Some(local) = local() else {
        return Vec::new();
    };
    HOMES
        .iter()
        .map(|parts| local.join(parts.iter().collect::<PathBuf>()))
        .collect()
}

/// Puts this user's Python on a command's `PATH`; what the command must be granted for it.
pub(super) fn offer(env: &mut BTreeMap<OsString, OsString>, policy: &SandboxPolicy) -> Nested {
    local().map_or_else(Nested::default, |local| offer_from(&local, env, policy))
}

/// [`offer`] with `local` as the local `AppData`.
pub(super) fn offer_from(
    local: &Path,
    env: &mut BTreeMap<OsString, OsString>,
    policy: &SandboxPolicy,
) -> Nested {
    grant(&installs(local), env, policy)
}

/// The Python a command under `policy` gets as `python`; `nested` as for [`offer`], which
/// isn't used without it.
pub(super) fn used(policy: Option<&SandboxPolicy>, nested: bool) -> CommandPython {
    let var = |name: &str| std::env::var_os(name);
    let system = SYSTEM_READ.iter().chain(&["SystemRoot"]);
    let system: Vec<PathBuf> = system.filter_map(|n| var(n)).map(PathBuf::from).collect();
    let none = SandboxPolicy {
        read: Vec::new(),
        read_write: Vec::new(),
        deny: Vec::new(),
        guard_repos: Vec::new(),
        network: Network::Blocked,
        local_ports: Vec::new(),
    };
    let local = local();
    used_from(
        local.as_deref(),
        nested,
        var("PATH").unwrap_or_default(),
        &system,
        policy.unwrap_or(&none),
    )
}

/// [`used`] with `local` as the local `AppData`, the user's `PATH` and the program folders
/// every command can read.
fn used_from(
    local: Option<&Path>,
    nested: bool,
    path: OsString,
    system: &[PathBuf],
    policy: &SandboxPolicy,
) -> CommandPython {
    // An empty `PATH` splits into one empty entry, but `offer` adds no separator to it.
    let own = if path.is_empty() {
        0
    } else {
        std::env::split_paths(&path).count()
    };
    // What a command gets: the same grants, and the same `PATH`.
    let mut env = BTreeMap::from([(OsString::from("PATH"), path)]);
    let granted = match local {
        Some(local) if nested => offer_from(local, &mut env, policy),
        _ => Nested::default(),
    };
    let readable: Vec<PathBuf> = system
        .iter()
        .chain(&policy.read)
        .chain(&policy.read_write)
        .chain(&granted.read)
        .map(|p| lower(p))
        .collect();
    let path = env.remove(OsStr::new("PATH")).unwrap_or_default();
    // Entries a command can't read are passed over, as Windows does, and not even looked at.
    let first = std::env::split_paths(&path).enumerate().find(|(_, dir)| {
        let entry = lower(dir);
        readable.iter().any(|r| entry.starts_with(r))
            && ["python.exe", "python.bat", "python.cmd"]
                .iter()
                .any(|name| dir.join(name).is_file())
    });
    let minor = first
        .as_ref()
        .and_then(|(_, dir)| version(dir.file_name()?.to_str()?))
        .map(|(minor, _)| minor);
    let store = local.and_then(store);
    CommandPython {
        found: first.is_some(),
        minor,
        on_path: first.as_ref().is_some_and(|(at, _)| *at < own),
        store_minor: match (&first, minor) {
            (None, _) => store,
            (Some(_), Some(minor)) => store.filter(|s| *s > minor),
            // Not known to be older.
            (Some(_), None) => None,
        },
    }
}

/// A path for comparing, whatever its ASCII case and form.
fn lower(path: &Path) -> PathBuf {
    let mut path = plain(path).into_os_string();
    path.make_ascii_lowercase();
    path.into()
}

/// The minor version of the newest Python 3 packaged in the Microsoft Store that this user
/// has, by the `python3.N.exe` alias Windows makes for each. (`python.exe` alone is there
/// without any: it opens the Store.) Only names are read: the aliases can't be opened.
fn store(local: &Path) -> Option<u32> {
    let aliases = std::fs::read_dir(local.join(r"Microsoft\WindowsApps")).ok()?;
    aliases
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_ascii_lowercase();
            let minor = name.strip_prefix("python3.")?.strip_suffix(".exe")?;
            minor.parse().ok()
        })
        .max()
}

/// The Python [`offer`] puts on `PATH`.
#[cfg(test)]
pub(super) fn newest() -> Option<PathBuf> {
    installs(&local()?).into_iter().next()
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

/// The grants for `installs` (newest first), with the first usable one added to the end of
/// `PATH`. Not its `Scripts`: where the user's `PATH` has another Python, `pip` would then
/// install packages for this one. `python -m pip` always matches.
fn grant(
    installs: &[PathBuf],
    env: &mut BTreeMap<OsString, OsString>,
    policy: &SandboxPolicy,
) -> Nested {
    let mut nested = Nested::default();
    let mut newest = None;
    for install in installs {
        let folder = plain(install);
        let within = |p: &PathBuf| folder.starts_with(plain(p));
        // In a folder the user granted, theirs is the grant that counts: a read-only one
        // here would take write access back.
        if !policy.read.iter().chain(&policy.read_write).any(within) {
            // The app's own data: never opened up from here.
            let overlaps = |p: &PathBuf| within(p) || plain(p).starts_with(&folder);
            if policy.deny.iter().any(overlaps) {
                continue;
            }
            let settings = install.join("pip.ini");
            match std::fs::symlink_metadata(&settings) {
                Ok(m) if m.is_file() => nested.deny.push(settings),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                // A link, or it can't be told: not certain to stay unreadable.
                _ => continue,
            }
            nested.read.push(install.clone());
        }
        newest.get_or_insert(folder);
    }
    if let Some(newest) = newest {
        // Fails only for a path with a quote in it, which Windows doesn't allow.
        if let Ok(added) = std::env::join_paths([newest]) {
            let path = env.entry("PATH".into()).or_default();
            if !path.is_empty() {
                path.push(OsStr::new(";"));
            }
            path.push(added);
        }
    }
    nested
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

    /// A run in the data root `C:\og` with one granted folder.
    fn policy(folder: &Path, writable: bool) -> SandboxPolicy {
        SandboxPolicy::for_run(
            Path::new(r"C:\og\ws"),
            [(folder.to_path_buf(), writable)],
            vec![r"C:\og".into()],
        )
    }

    fn path_of(env: &BTreeMap<OsString, OsString>) -> Option<&str> {
        env.get(OsStr::new("PATH"))?.to_str()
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
    fn installs_are_granted_and_the_newest_ends_the_path() {
        let policy = policy(Path::new(r"D:\proj"), true);
        let (new, old) = (
            PathBuf::from(r"\\?\C:\u\Python312"),
            PathBuf::from(r"C:\u\Python39"),
        );
        let start = r"C:\Windows;C:\Tools";
        let mut env = BTreeMap::from([("PATH".into(), start.into())]);
        assert_eq!(grant(&[], &mut env, &policy), Nested::default());
        assert_eq!(path_of(&env), Some(start));

        let nested = grant(&[new.clone(), old.clone()], &mut env, &policy);
        assert_eq!(nested.read, [new.clone(), old]);
        assert!(nested.deny.is_empty());
        assert_eq!(path_of(&env), Some(r"C:\Windows;C:\Tools;C:\u\Python312"));

        // No `PATH` to add to.
        let mut env = BTreeMap::new();
        grant(&[new], &mut env, &policy);
        assert_eq!(path_of(&env), Some(r"C:\u\Python312"));
    }

    #[test]
    fn an_install_in_a_folder_the_user_granted_keeps_that_grant() {
        for writable in [true, false] {
            let mut env = BTreeMap::new();
            let policy = policy(Path::new(r"\\?\C:\u"), writable);
            let nested = grant(&[r"C:\u\Python312".into()], &mut env, &policy);
            assert_eq!(nested, Nested::default());
            assert_eq!(path_of(&env), Some(r"C:\u\Python312"));
        }
    }

    #[test]
    fn an_install_that_overlaps_the_apps_data_isnt_offered() {
        let policy = policy(Path::new(r"D:\proj"), false);
        for install in [r"C:\og\Python312", r"C:\"] {
            let mut env = BTreeMap::new();
            let nested = grant(&[install.into()], &mut env, &policy);
            assert_eq!((nested, path_of(&env)), (Nested::default(), None));
        }
    }

    #[test]
    fn the_python_commands_get_is_told_from_the_users_own() {
        let local = Local::new();
        let none = policy(Path::new(r"D:\proj"), false);
        let files = local.0.join("Program Files");
        let system = [files.clone()];
        let used = |path: &str, nested: bool| {
            used_from(Some(&local.0), nested, path.into(), &system, &none)
        };
        let python = |minor, on_path, store_minor| CommandPython {
            found: true,
            minor: Some(minor),
            on_path,
            store_minor,
        };
        assert_eq!(used("", true), CommandPython::default());

        // Without a package, the alias that opens the Store is there alone.
        let aliases = local.0.join(r"Microsoft\WindowsApps");
        std::fs::create_dir_all(&aliases).unwrap();
        let alias = |name: &str| std::fs::write(aliases.join(name), "").unwrap();
        alias("python.exe");
        alias("python3.exe");
        let hidden = plain(&aliases).display().to_string();
        assert_eq!(used(&hidden, true), CommandPython::default());
        alias("python3.9.exe");
        alias("python3.12.exe");
        alias("pythonw3.13.exe");
        let only_store = CommandPython {
            store_minor: Some(12),
            ..Default::default()
        };
        assert_eq!(used(&hidden, true), only_store);

        // An older one from python.org is what commands get; the Store's is hidden, though
        // the user's `PATH` leads to it.
        let old = local.install(r"Programs\Python\Python39");
        assert_eq!(used(&hidden, true), python(9, false, Some(12)));
        assert_eq!(used("", true), python(9, false, Some(12)));
        assert_eq!(used(&hidden, false), only_store);

        // On the user's `PATH`, it stays the one when a newer one is installed.
        let new = local.install(r"Programs\Python\Python312");
        assert_eq!(used(&hidden, true), python(12, false, None));
        let on_path = plain(&old).display().to_string().to_uppercase();
        let on_path = format!("{hidden};{on_path}");
        assert_eq!(used(&on_path, true), python(9, true, Some(12)));

        // One for all users, and one whose folder doesn't tell its version.
        let all = local.install(r"Program Files\Python311");
        let all = plain(&all).display().to_string();
        assert_eq!(used(&all, true), python(11, true, Some(12)));
        let other = files.join("Tools");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("python.bat"), "").unwrap();
        let other = plain(&other).display().to_string();
        let unknown = used(&format!("{other};{all}"), true);
        assert!(unknown.found && unknown.on_path, "{unknown:?}");
        assert_eq!((unknown.minor, unknown.store_minor), (None, None));

        // In a folder granted to the run.
        let mine = local.install(r"mine\Python310");
        let granted = policy(mine.parent().unwrap(), false);
        let path: OsString = plain(&mine).into();
        let run = |policy| used_from(Some(&local.0), true, path.clone(), &system, policy);
        assert_eq!(run(&granted), python(10, true, Some(12)));
        assert_eq!(run(&none), python(12, false, None));
        drop(new);
    }

    #[test]
    fn pips_settings_stay_unreadable() {
        let local = Local::new();
        let policy = policy(Path::new(r"D:\proj"), false);
        let old = local.install(r"Programs\Python\Python39");
        let new = local.install(r"Programs\Python\Python312");
        std::fs::write(new.join("pip.ini"), "[global]").unwrap();
        let mut env = BTreeMap::new();
        let nested = offer_from(&local.0, &mut env, &policy);
        assert_eq!(nested.read, [new.clone(), old.clone()]);
        assert_eq!(nested.deny, [new.join("pip.ini")]);
        assert_eq!(path_of(&env), plain(&new).to_str());

        // Not a file that can be denied for sure: another version is used.
        std::fs::remove_file(new.join("pip.ini")).unwrap();
        junction(&new.join("pip.ini"), &old);
        let mut env = BTreeMap::new();
        let nested = offer_from(&local.0, &mut env, &policy);
        assert_eq!((nested.read, nested.deny), (vec![old.clone()], vec![]));
        assert_eq!(path_of(&env), plain(&old).to_str());
    }
}
