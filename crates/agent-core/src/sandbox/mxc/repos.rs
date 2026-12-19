//! Git's executable configuration in read-write granted folders (#182), the Windows
//! counterpart of Seatbelt's `REPO_METADATA`.
//!
//! Git runs hooks and the commands its configuration names (`core.fsmonitor`,
//! `core.hooksPath`, aliases) as the user, outside any sandbox, so what a command plants in a
//! granted repository's git folder would run at the user's next `git` command, or at the
//! `git status` their shell prompt or editor runs on its own. A BaseContainer has no rules by
//! name or pattern, only paths, and its rules follow the files and folders that exist when
//! the command starts (a folder renamed during the command takes them along; tested live).
//! So before each command [`Guard::plan`] looks for git folders in the read-write granted
//! folders: `.git` folders, gitfiles (`.git` files: a submodule's or linked worktree's
//! checkout) and the git folders they point to, and the git folders in `modules/` and
//! `worktrees/`. The walk is bounded ([`MAX_FOLDERS`], [`MAX_DEPTH`], [`SKIP`]). In each git
//! folder it:
//!
//! - makes the [`PROTECTED`] entries that exist read-only; inside `modules` and `worktrees`,
//!   each git folder is read-write again (its own protected entries read-only in turn), so
//!   commits work in submodules and linked worktrees, while nothing can be added to those
//!   folders or moved into or out of them;
//! - makes every gitfile read-only;
//! - holds the git folder open without delete sharing until the command ends, so neither it
//!   nor a folder above it can be renamed or removed: Windows refuses to rename a folder
//!   while something below it is open;
//! - after the command, moves aside a protected entry that was missing at its start and now
//!   exists ([`Guard::finish`]), and says so in the command's result.
//!
//! What this leaves open, documented for users: a repository created during a command (the
//! next command's walk protects it from then on), one past the walk's limits or in a skipped
//! folder, and a protected entry that was missing at the start, from the moment the command
//! creates it until the command ends.

use std::collections::{BTreeSet, VecDeque};
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::plain;

/// What a command may not change in a git folder: what git runs or reads its configuration
/// from (`commondir` names the folder whose `config` and `hooks` git uses), and the folders
/// holding other git folders (`modules`, `worktrees`). `info` holds `attributes`; it's
/// protected whole, `info/exclude` included.
pub(super) const PROTECTED: &[&str] = &[
    "config",
    "config.worktree",
    "commondir",
    "hooks",
    "info",
    "modules",
    "worktrees",
];

/// The protected folders that hold git folders: a submodule's (`modules/<name>`, where a
/// name may have slashes) or a linked worktree's (`worktrees/<name>`).
const NESTED: &[&str] = &["modules", "worktrees"];

/// Folders the walk doesn't enter: dependencies, build output and tools' caches and data,
/// large and with no repository the user works in. Any letter case.
const SKIP: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".tox",
    ".gradle",
    ".next",
    "bower_components",
    "AppData",
    ".cache",
    ".cargo",
    ".rustup",
    ".npm",
    ".nuget",
    ".m2",
];

/// How deep below a granted folder the walk looks for `.git` entries.
const MAX_DEPTH: usize = 8;

/// Most folders listed for one command, all granted folders together (a granted home folder
/// would otherwise be listed in full before every command).
const MAX_FOLDERS: usize = 5_000;

/// Most git folders protected for one command. Each adds up to eight paths to the request.
const MAX_GIT_DIRS: usize = 256;

/// How deep below `modules` or `worktrees` git folders are looked for.
const MAX_NESTED_DEPTH: usize = 4;

/// Most bytes of a gitfile read for the path it points to.
const MAX_GITFILE: u64 = 4096;

/// The protection for one command, held until it ends.
#[derive(Debug, Default)]
pub(super) struct Guard {
    /// Read-only paths inside the read-write grants (plain, not verbatim).
    pub read: Vec<PathBuf>,
    /// Read-write again inside those: the git folders in `modules` and `worktrees`.
    pub read_write: Vec<PathBuf>,
    /// Protected entries that were missing at the start: [`Guard::finish`] moves aside any
    /// that exist after the command.
    watch: Vec<PathBuf>,
    /// The git folders, open without delete sharing.
    held: Vec<File>,
    /// A limit was reached: not every git folder was found or protected.
    pub incomplete: bool,
}

impl Guard {
    /// Finds the git folders in `roots` (canonical read-write granted folders) and holds
    /// each open. `Err` when one can't be held: the command is refused rather than run
    /// with a git folder that could be swapped.
    pub fn plan(roots: &[PathBuf]) -> Result<Self, String> {
        let mut walk = Walk {
            roots,
            folders: 0,
            git_dirs: Vec::new(),
            seen: BTreeSet::new(),
            gitfiles: Vec::new(),
            incomplete: false,
        };
        for root in roots {
            // A granted folder inside a git folder: that one's protected entries in the grant.
            if let Some(git) = root
                .ancestors()
                .find(|a| a.file_name().is_some_and(is_dot_git))
            {
                walk.git_dir(git.to_path_buf());
            }
            walk.find(root);
        }
        let mut guard = Self {
            incomplete: walk.incomplete,
            ..Self::default()
        };
        let mut read = Vec::new();
        let mut read_write = Vec::new();
        let mut i = 0;
        while i < walk.git_dirs.len() {
            let dir = walk.git_dirs[i].clone();
            i += 1;
            if walk.within(&dir) {
                guard.held.push(hold(&dir)?);
            }
            for name in PROTECTED {
                let path = dir.join(name);
                match std::fs::symlink_metadata(&path) {
                    Ok(meta) => {
                        if NESTED.contains(name) && meta.is_dir() {
                            for nested in walk.nested(&path) {
                                read_write.push(nested.clone());
                                walk.git_dir(nested);
                            }
                        }
                        read.push(path);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => guard.watch.push(path),
                    Err(e) => {
                        tracing::debug!(path = %path.display(), error = %e, "git guard: unreadable");
                    }
                }
            }
        }
        read.extend(walk.gitfiles.iter().cloned());
        // Only what's in a grant: anything else isn't writable, and listing it would grant
        // reading it.
        let keep = |paths: Vec<PathBuf>| -> Vec<PathBuf> {
            let mut kept: Vec<PathBuf> = Vec::new();
            for p in paths {
                let p = plain(&p);
                if walk.within(&p) && !kept.contains(&p) {
                    kept.push(p);
                }
            }
            kept
        };
        guard.read = keep(read);
        guard.read_write = keep(read_write);
        guard.watch.retain(|p| walk.within(p));
        guard.incomplete |= walk.incomplete;
        Ok(guard)
    }

    /// Whether there's no git folder to protect.
    pub fn is_empty(&self) -> bool {
        self.held.is_empty() && self.read.is_empty() && self.watch.is_empty()
    }

    /// How many git folders are held.
    pub fn git_dirs(&self) -> usize {
        self.held.len()
    }

    /// After the command (its processes gone): moves aside each protected entry that was
    /// missing at its start and now exists, to `<name>.blocked` beside it, which git never
    /// reads. Notes for the model on what was moved, or couldn't be.
    pub fn finish(&self) -> Vec<String> {
        let mut moved = Vec::new();
        let mut stuck = Vec::new();
        for path in &self.watch {
            if std::fs::symlink_metadata(path).is_err() {
                continue;
            }
            let shown = plain(path).display().to_string();
            match move_aside(path) {
                Ok(to) => {
                    tracing::warn!(path = %shown, "git guard: moved aside what a command created");
                    let to = to
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    moved.push(format!("`{shown}` (now `{to}`)"));
                }
                Err(e) => {
                    tracing::error!(path = %shown, error = %e, "git guard: couldn't move aside");
                    stuck.push(format!("`{shown}` ({e})"));
                }
            }
        }
        let mut notes = Vec::new();
        if !moved.is_empty() {
            notes.push(format!(
                "The sandbox moved aside what this command created in a repository's git \
                 folder, which git would otherwise read or run outside the sandbox: {}. \
                 Commands can't add git configuration, hooks, submodules or linked worktrees to \
                 a repository in a granted folder; if the task needs that, ask the user to do it.",
                moved.join(", ")
            ));
        }
        if !stuck.is_empty() {
            notes.push(format!(
                "This command created {} in a repository's git folder, and the sandbox couldn't \
                 move it aside. Tell the user to remove it before they run git in that folder: \
                 git would read or run it outside the sandbox.",
                stuck.join(", ")
            ));
        }
        notes
    }
}

/// The walk for one [`Guard::plan`].
struct Walk<'a> {
    roots: &'a [PathBuf],
    /// Folders listed so far.
    folders: usize,
    /// Git folders found, in order; protected in that order, those found while protecting
    /// one included.
    git_dirs: Vec<PathBuf>,
    /// Their lowercase forms (NTFS names are case-insensitive).
    seen: BTreeSet<String>,
    gitfiles: Vec<PathBuf>,
    incomplete: bool,
}

impl Walk<'_> {
    fn within(&self, path: &Path) -> bool {
        let path = plain(path);
        self.roots.iter().any(|r| path.starts_with(plain(r)))
    }

    /// Counts a folder listed; false (and the walk incomplete) past [`MAX_FOLDERS`].
    fn budget(&mut self) -> bool {
        if self.folders >= MAX_FOLDERS {
            self.incomplete = true;
            return false;
        }
        self.folders += 1;
        true
    }

    /// Looks for `.git` entries in `root`, breadth first, never inside a `.git` folder nor
    /// through a link (a linked folder is looked at where it is, if granted).
    fn find(&mut self, root: &Path) {
        let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
        while let Some((dir, depth)) = queue.pop_front() {
            if !self.budget() {
                tracing::warn!(max = MAX_FOLDERS, "git guard: folder limit reached");
                return;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                // On Windows the type comes with the listing: `is_dir` and `is_file` are
                // false for links (symbolic links, junctions).
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let name = entry.file_name();
                if is_dot_git(&name) {
                    let path = entry.path();
                    if kind.is_dir() {
                        self.git_dir(path);
                    } else if kind.is_file() {
                        self.gitfile(path);
                    } else if let Ok(target) = std::fs::canonicalize(&path) {
                        // A linked `.git`: what git reads through it, if it's in a grant. The
                        // link itself can't be protected.
                        if target.is_dir() {
                            self.git_dir(target);
                        } else if target.is_file() {
                            self.gitfile(target);
                        }
                    }
                    continue;
                }
                if kind.is_dir() && depth < MAX_DEPTH && !skipped(&name) {
                    queue.push_back((entry.path(), depth + 1));
                }
            }
        }
    }

    fn git_dir(&mut self, path: PathBuf) {
        if !self.seen.insert(path.to_string_lossy().to_lowercase()) {
            return;
        }
        if self.git_dirs.len() >= MAX_GIT_DIRS {
            self.incomplete = true;
            tracing::warn!(max = MAX_GIT_DIRS, "git guard: repository limit reached");
            return;
        }
        self.git_dirs.push(path);
    }

    /// A `.git` file: read-only itself, and the git folder it points to (`gitdir: <path>`)
    /// protected too when it's in a grant. Its text was perhaps written by a command, so
    /// only a bounded first line is read, and the path is only looked at.
    fn gitfile(&mut self, path: PathBuf) {
        let mut text = String::new();
        let read = File::open(&path).and_then(|f| f.take(MAX_GITFILE).read_to_string(&mut text));
        let target = read
            .ok()
            .and_then(|_| text.lines().next()?.strip_prefix("gitdir:").map(str::trim))
            .filter(|t| !t.is_empty())
            .map(|t| match path.parent() {
                Some(parent) if Path::new(t).is_relative() => parent.join(t),
                _ => PathBuf::from(t),
            })
            .and_then(|t| std::fs::canonicalize(t).ok());
        if let Some(target) = target.filter(|t| t.is_dir() && self.within(t)) {
            self.git_dir(target);
        }
        self.gitfiles.push(path);
    }

    /// The git folders in `folder` (a `modules` or `worktrees` folder): the folders below it
    /// with a `HEAD` entry, not looked inside (theirs are found when each is protected).
    fn nested(&mut self, folder: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![(folder.to_path_buf(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if !self.budget() {
                return found;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let path = entry.path();
                if std::fs::symlink_metadata(path.join("HEAD")).is_ok() {
                    found.push(path);
                } else if depth + 1 < MAX_NESTED_DEPTH {
                    stack.push((path, depth + 1));
                }
            }
        }
        found
    }
}

/// Whether git on Windows reads an entry with this name as `.git`: any letter case. (A
/// name with trailing dots or spaces is a different entry, which Windows' own file calls
/// can't name; git doesn't read it.)
fn is_dot_git(name: &std::ffi::OsStr) -> bool {
    name.eq_ignore_ascii_case(".git")
}

fn skipped(name: &std::ffi::OsStr) -> bool {
    SKIP.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// Opens the folder `dir` so that it can't be renamed or deleted while open (no delete
/// sharing), nor can any folder above it.
fn hold(dir: &Path) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt as _;
    // Needed to open a folder.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;
    // Read access, not just attributes: a handle with only attribute access doesn't take
    // part in sharing checks.
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
        .map_err(|e| {
            format!(
                "the git folder `{}` couldn't be protected ({e})",
                plain(dir).display()
            )
        })
}

/// Renames `path` to the first free `<name>.blocked`, `<name>.blocked-2`, … beside it. A
/// link is renamed itself, never followed.
fn move_aside(path: &Path) -> std::io::Result<PathBuf> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    for n in 1..=100 {
        let to = path.with_file_name(if n == 1 {
            format!("{name}.blocked")
        } else {
            format!("{name}.blocked-{n}")
        });
        match std::fs::symlink_metadata(&to) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::rename(path, &to)?;
                return Ok(to);
            }
            _ => continue,
        }
    }
    Err(std::io::Error::other("no free name beside it"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder standing in for a read-write grant, removed when dropped.
    struct Grant(PathBuf);

    impl Grant {
        fn new() -> Self {
            let base =
                std::env::temp_dir().join(format!("opengent-guard-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&base).unwrap();
            Self(std::fs::canonicalize(base).unwrap())
        }

        fn dirs(&self, dirs: &[&str]) -> &Self {
            for d in dirs {
                std::fs::create_dir_all(self.0.join(d)).unwrap();
            }
            self
        }

        fn files(&self, files: &[(&str, &str)]) -> &Self {
            for (f, text) in files {
                let path = self.0.join(f);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            self
        }

        /// `rel` in the plain form requests use.
        fn p(&self, rel: &str) -> PathBuf {
            plain(&self.0.join(rel))
        }

        fn ps(&self, rels: &[&str]) -> Vec<PathBuf> {
            rels.iter().map(|r| self.p(r)).collect()
        }

        fn plan(&self) -> Guard {
            Guard::plan(std::slice::from_ref(&self.0)).unwrap()
        }
    }

    impl Drop for Grant {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sorted(mut v: Vec<PathBuf>) -> Vec<PathBuf> {
        v.sort();
        v
    }

    /// A repository as `git init` leaves it, plus a commit's worth of working files.
    fn repo(g: &Grant, at: &str) {
        g.dirs(&[
            &format!(r"{at}\.git\hooks"),
            &format!(r"{at}\.git\info"),
            &format!(r"{at}\.git\objects\ab"),
            &format!(r"{at}\.git\refs\heads"),
        ])
        .files(&[
            (&format!(r"{at}\.git\HEAD"), "ref: refs/heads/main\n"),
            (&format!(r"{at}\.git\config"), "[core]\n"),
            (&format!(r"{at}\.git\info\exclude"), ""),
            (&format!(r"{at}\.git\refs\heads\config"), "0000\n"),
        ]);
    }

    #[test]
    fn a_repositorys_protected_entries_are_read_only_and_the_missing_ones_watched() {
        let g = Grant::new();
        repo(&g, "proj");
        let guard = g.plan();
        assert_eq!(
            sorted(guard.read.clone()),
            sorted(g.ps(&[r"proj\.git\config", r"proj\.git\hooks", r"proj\.git\info"]))
        );
        assert!(guard.read_write.is_empty());
        // Objects, refs (a branch named `config` included), HEAD: untouched.
        for kept in [
            r"proj\.git\objects",
            r"proj\.git\refs\heads\config",
            r"proj\.git\HEAD",
        ] {
            assert!(
                !guard.read.iter().any(|r| g.p(kept).starts_with(r)),
                "{kept}"
            );
        }
        let watched: Vec<PathBuf> = guard.watch.iter().map(|p| plain(p)).collect();
        assert_eq!(
            sorted(watched),
            sorted(g.ps(&[
                r"proj\.git\config.worktree",
                r"proj\.git\commondir",
                r"proj\.git\modules",
                r"proj\.git\worktrees",
            ]))
        );
        assert_eq!(guard.git_dirs(), 1);
        assert!(!guard.incomplete);
    }

    #[test]
    fn submodules_and_worktrees_stay_writable_inside_protected_folders() {
        let g = Grant::new();
        repo(&g, "proj");
        g.dirs(&[
            r"proj\.git\modules\libs\a\hooks",
            r"proj\.git\worktrees\wt\refs",
        ])
        .files(&[
            // A submodule named `libs/a`, its checkout's gitfile pointing back.
            (r"proj\.git\modules\libs\a\HEAD", "x"),
            (r"proj\.git\modules\libs\a\config", "[core]\n"),
            (r"proj\libs\a\.git", "gitdir: ../../.git/modules/libs/a\n"),
            // A linked worktree beside the repository.
            (r"proj\.git\worktrees\wt\HEAD", "x"),
            (r"proj\.git\worktrees\wt\commondir", "../..\n"),
        ]);
        // As git writes it: absolute, with forward slashes.
        let wt_gitfile = format!(
            "gitdir: {}\n",
            plain(&g.0.join(r"proj\.git\worktrees\wt"))
                .display()
                .to_string()
                .replace('\\', "/")
        );
        g.files(&[(r"wt\.git", &wt_gitfile)]);
        let guard = g.plan();
        assert_eq!(
            sorted(guard.read_write.clone()),
            sorted(g.ps(&[r"proj\.git\modules\libs\a", r"proj\.git\worktrees\wt"]))
        );
        for ro in [
            r"proj\.git\modules",
            r"proj\.git\worktrees",
            r"proj\.git\modules\libs\a\config",
            r"proj\.git\modules\libs\a\hooks",
            r"proj\.git\worktrees\wt\commondir",
            r"proj\libs\a\.git",
            r"wt\.git",
        ] {
            assert!(guard.read.contains(&g.p(ro)), "{ro}: {:?}", guard.read);
        }
        assert!(guard
            .watch
            .iter()
            .any(|w| plain(w) == g.p(r"proj\.git\worktrees\wt\config.worktree")));
        assert_eq!(guard.git_dirs(), 3);
    }

    #[test]
    fn a_gitfile_pointing_elsewhere_in_the_grant_protects_that_folder_and_not_outside_it() {
        let g = Grant::new();
        g.dirs(&[r"store\hooks"])
            .files(&[(r"store\HEAD", "x"), (r"store\config", "[core]\n")])
            .files(&[(r"proj\.git", "gitdir: ../store\n")]);
        let outside = Grant::new();
        outside.files(&[(r"config", "[core]\n"), ("HEAD", "x")]);
        g.files(&[(r"other\.git", &format!("gitdir: {}\n", outside.0.display()))]);
        let guard = g.plan();
        for ro in [r"store\config", r"store\hooks", r"proj\.git", r"other\.git"] {
            assert!(guard.read.contains(&g.p(ro)), "{ro}: {:?}", guard.read);
        }
        assert!(
            guard.read.iter().all(|p| p.starts_with(plain(&g.0))),
            "{:?}",
            guard.read
        );
        assert_eq!(guard.git_dirs(), 1);
    }

    #[test]
    fn the_walk_skips_dependencies_and_stops_at_its_depth() {
        let g = Grant::new();
        repo(&g, r"NODE_MODULES\pkg");
        repo(&g, r"a\b\c\d\e\f\g\h\i");
        repo(&g, r"a\b\c\d\e\f\g\near");
        // Any letter case.
        g.dirs(&[r"upper\.GIT\hooks"])
            .files(&[(r"upper\.GIT\HEAD", ""), (r"upper\.GIT\CONFIG", "")]);
        let guard = g.plan();
        assert!(guard.read.contains(&g.p(r"a\b\c\d\e\f\g\near\.git\config")));
        assert!(guard.read.contains(&g.p(r"upper\.GIT\config")), "{guard:?}");
        assert!(guard.read.contains(&g.p(r"upper\.GIT\hooks")), "{guard:?}");
        assert!(!guard
            .read
            .iter()
            .any(|p| p.starts_with(g.p("NODE_MODULES"))));
        assert!(!guard
            .read
            .iter()
            .any(|p| p.starts_with(g.p(r"a\b\c\d\e\f\g\h\i"))));
    }

    #[test]
    fn a_grant_inside_a_git_folder_protects_whats_in_the_grant() {
        let g = Grant::new();
        repo(&g, "proj");
        let root = g.0.join(r"proj\.git");
        let guard = Guard::plan(std::slice::from_ref(&root)).unwrap();
        assert!(guard.read.contains(&g.p(r"proj\.git\config")), "{guard:?}");
        // Inside `objects` there's nothing to protect, and nothing above it is listed.
        let root = g.0.join(r"proj\.git\objects");
        let guard = Guard::plan(std::slice::from_ref(&root)).unwrap();
        assert!(guard.read.is_empty() && guard.watch.is_empty(), "{guard:?}");
    }

    #[test]
    fn a_folder_without_repositories_needs_nothing() {
        let g = Grant::new();
        g.dirs(&[r"src\config", r"hooks"])
            .files(&[(r"src\HEAD", "")]);
        let guard = g.plan();
        assert!(guard.is_empty(), "{guard:?}");
    }

    #[test]
    fn a_held_git_folder_and_those_above_it_cant_be_renamed_until_the_guard_ends() {
        let g = Grant::new();
        repo(&g, r"a\proj");
        let guard = g.plan();
        assert!(std::fs::rename(g.0.join(r"a\proj\.git"), g.0.join(r"a\proj\moved")).is_err());
        assert!(std::fs::rename(g.0.join("a"), g.0.join("b")).is_err());
        // Its contents still change.
        std::fs::write(g.0.join(r"a\proj\.git\index"), "x").unwrap();
        drop(guard);
        std::fs::rename(g.0.join("a"), g.0.join("b")).unwrap();
    }

    #[test]
    fn what_a_command_created_in_place_of_a_missing_entry_is_moved_aside() {
        let g = Grant::new();
        repo(&g, "proj");
        let guard = g.plan();
        assert!(guard.finish().is_empty());
        g.dirs(&[r"proj\.git\modules\evil"]).files(&[
            (r"proj\.git\COMMONDIR", "../elsewhere\n"),
            (r"proj\.git\commondir.blocked", "in the way"),
        ]);
        let notes = guard.finish();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("commondir.blocked-2") && notes[0].contains("modules.blocked"),
            "{notes:?}"
        );
        let git = g.0.join(r"proj\.git");
        assert!(!git.join("commondir").exists() && !git.join("modules").exists());
        assert_eq!(
            std::fs::read_to_string(git.join("commondir.blocked-2")).unwrap(),
            "../elsewhere\n"
        );
        assert!(git.join(r"modules.blocked\evil").is_dir());
        assert_eq!(
            std::fs::read_to_string(git.join("commondir.blocked")).unwrap(),
            "in the way"
        );
    }
}
