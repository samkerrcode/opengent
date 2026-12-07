//! Where a file a native tool wrote lives on the host, for the user only. The model never
//! sees absolute paths; this resolves a tool call's relative `path` argument through the same
//! `Roots::resolve` the tools use, over the workspace and the scope's *current* granted
//! folders, so a forged or stale path can't point anywhere a tool couldn't have touched.

use std::path::{Path, PathBuf};

use serde::Serialize;
use ts_rs::TS;

use super::paths::{Access, Root, Roots};
use super::{NativeTools, NativeToolsConfig};
use crate::config::is_link_or_reparse;
use crate::domain::ChatId;

/// A file native tools can reach, as shown on its tool card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct NativeFileLocation {
    /// Absolute path, copied by "Copy path".
    pub path: String,
    /// The same path shortened with `~` for the home folder, for display.
    pub display: String,
    /// A shell command that changes to the file's folder, quoted for this OS. `None` when the
    /// folder's path contains control characters, which shouldn't go on the clipboard.
    pub cd_command: Option<String>,
}

impl NativeTools {
    /// Resolves a tool call's `path` for the chat whose scope folders are `config`. `None` when
    /// the workspace, the grant or the file no longer exists, or the path isn't one a tool
    /// could use. Never creates the workspace.
    pub fn locate(
        &self,
        chat_id: ChatId,
        config: &NativeToolsConfig,
        path: &str,
    ) -> Option<NativeFileLocation> {
        let file = self.resolve_existing(chat_id, config, path)?;
        let dir = file.parent()?;
        Some(NativeFileLocation {
            path: plain(&file),
            display: self.shorten(&file),
            cd_command: Some(plain(dir))
                .filter(|d| !d.chars().any(char::is_control))
                .map(|d| cd_command(&d)),
        })
    }

    /// The canonical host path of an existing regular file at `path`, resolved like a tool
    /// call. Used to reveal it in the OS file manager.
    pub fn resolve_existing(
        &self,
        chat_id: ChatId,
        config: &NativeToolsConfig,
        path: &str,
    ) -> Option<PathBuf> {
        let roots = Roots {
            workspace: Root {
                alias: None,
                path: self.existing_workspace(chat_id)?,
                writable: true,
            },
            folders: self.roots_for(config).0,
        };
        let resolved = roots.resolve(path, Access::Read).ok()?;
        if resolved.is_root() || !std::fs::metadata(&resolved.path).is_ok_and(|m| m.is_file()) {
            return None;
        }
        Some(resolved.path)
    }

    /// The chat's workspace if it exists as a real direct child of the workspaces directory.
    fn existing_workspace(&self, chat_id: ChatId) -> Option<PathBuf> {
        let dir = self.workspace_path(chat_id);
        let meta = std::fs::symlink_metadata(&dir).ok()?;
        if is_link_or_reparse(&meta) || !meta.is_dir() {
            return None;
        }
        let canon = std::fs::canonicalize(&dir).ok()?;
        (canon.parent() == Some(self.workspaces.as_path())).then_some(canon)
    }

    fn shorten(&self, path: &Path) -> String {
        match self.home.as_ref().and_then(|h| path.strip_prefix(h).ok()) {
            Some(rest) if rest.as_os_str().is_empty() => "~".into(),
            Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
            None => plain(path),
        }
    }
}

/// A path as the user knows it: Windows canonical paths are verbatim (`\\?\C:\…`,
/// `\\?\UNC\server\share\…`); the prefix is dropped.
fn plain(path: &Path) -> String {
    let s = path.display().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        s
    }
}

fn cd_command(dir: &str) -> String {
    if cfg!(windows) {
        windows_cd(dir)
    } else {
        posix_cd(dir)
    }
}

/// POSIX shells: single quotes take everything literally; a `'` is closed, escaped, reopened.
fn posix_cd(dir: &str) -> String {
    format!("cd '{}'", dir.replace('\'', r"'\''"))
}

/// PowerShell treats these as single quotes: inside a single-quoted string each must be
/// doubled to stay literal.
const PS_SINGLE_QUOTES: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];
/// Characters that make `pushd "…"` unsafe or wrong: cmd expands `%`; PowerShell expands
/// `$` and `` ` ``, treats `[` `]` as wildcards, and ends a double-quoted string at its
/// typographic double quotes (`“ ” „`, all legal in file names, unlike `"`).
const PUSHD_UNSAFE: [char; 8] = ['%', '$', '`', '[', ']', '\u{201C}', '\u{201D}', '\u{201E}'];

/// `pushd "…"` changes folder (and drive) in both cmd and PowerShell. A path it can't carry
/// safely, or one with a typographic single quote, gets PowerShell's literal form instead
/// (PowerShell only; cmd can't express such paths safely).
fn windows_cd(dir: &str) -> String {
    // A plain `'` is safe inside `pushd "…"`; the typographic ones are not.
    if dir.contains(PUSHD_UNSAFE) || dir.contains(&PS_SINGLE_QUOTES[1..]) {
        let mut quoted = String::with_capacity(dir.len() + 2);
        for c in dir.chars() {
            quoted.push(c);
            if PS_SINGLE_QUOTES.contains(&c) {
                quoted.push(c);
            }
        }
        format!("Set-Location -LiteralPath '{quoted}'")
    } else {
        format!("pushd \"{dir}\"")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::test_support::fixture;
    use crate::native::NativeFolder;

    fn chat() -> ChatId {
        ChatId::new()
    }

    #[test]
    fn locates_a_workspace_file_without_creating_the_workspace() {
        let f = fixture();
        let id = chat();
        let none = NativeToolsConfig::default();
        assert_eq!(f.native.locate(id, &none, "a.py"), None);
        assert!(
            !f.native.workspace_path(id).exists(),
            "lookups never create it"
        );

        let ws = f.native.ensure_workspace(id).unwrap();
        std::fs::create_dir(ws.join("sub")).unwrap();
        std::fs::write(ws.join("sub/a.py"), "print(1)").unwrap();
        let loc = f.native.locate(id, &none, "sub/a.py").unwrap();
        assert_eq!(loc.path, plain(&ws.join("sub").join("a.py")));
        assert!(loc.cd_command.unwrap().contains(&plain(&ws.join("sub"))));
        // Missing files, folders and the root itself aren't locations.
        assert_eq!(f.native.locate(id, &none, "sub/missing.py"), None);
        assert_eq!(f.native.locate(id, &none, "sub"), None);
        assert_eq!(f.native.locate(id, &none, "."), None);
    }

    #[test]
    fn refuses_paths_a_tool_could_not_use() {
        let f = fixture();
        let id = chat();
        let none = NativeToolsConfig::default();
        f.native.ensure_workspace(id).unwrap();
        let outside = f.tmp.join("secret.txt");
        std::fs::write(&outside, "x").unwrap();
        for bad in [
            outside.display().to_string(),
            "../secret.txt".into(),
            "~/secret.txt".into(),
            "@nope/secret.txt".into(),
        ] {
            assert_eq!(f.native.locate(id, &none, &bad), None, "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_out_of_the_workspace() {
        let f = fixture();
        let id = chat();
        let ws = f.native.ensure_workspace(id).unwrap();
        let outside = f.tmp.join("secret.txt");
        std::fs::write(&outside, "x").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("link.txt")).unwrap();
        assert_eq!(
            f.native
                .locate(id, &NativeToolsConfig::default(), "link.txt"),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn no_cd_command_for_folders_with_control_characters() {
        let f = fixture();
        let id = chat();
        let ws = f.native.ensure_workspace(id).unwrap();
        let odd = ws.join("a\nb");
        std::fs::create_dir(&odd).unwrap();
        std::fs::write(odd.join("x.sh"), "").unwrap();
        let loc = f
            .native
            .locate(id, &NativeToolsConfig::default(), "a\nb/x.sh")
            .unwrap();
        assert_eq!(loc.cd_command, None);
    }

    #[test]
    fn locates_files_in_currently_granted_folders_only() {
        let f = fixture();
        let id = chat();
        f.native.ensure_workspace(id).unwrap();
        let proj = f.tmp.join("proj");
        std::fs::create_dir(&proj).unwrap();
        std::fs::write(proj.join("x.rs"), "").unwrap();
        let config = NativeToolsConfig {
            folders: vec![NativeFolder {
                name: "proj".into(),
                path: std::fs::canonicalize(&proj).unwrap().display().to_string(),
                writable: false,
            }],
            domains: vec!["example.com".into()],
        };
        let loc = f.native.locate(id, &config, "@proj/x.rs").unwrap();
        assert_eq!(
            loc.path,
            plain(&std::fs::canonicalize(proj.join("x.rs")).unwrap())
        );
        assert_eq!(
            f.native
                .locate(id, &NativeToolsConfig::default(), "@proj/x.rs"),
            None,
            "revoked grant"
        );
    }

    #[test]
    fn cd_commands_quote_safely() {
        assert_eq!(posix_cd("/Users/a b/it's"), r"cd '/Users/a b/it'\''s'");
        assert_eq!(windows_cd(r"C:\Users\a b"), r#"pushd "C:\Users\a b""#);
        assert_eq!(
            windows_cd(r"C:\Users\o'neil\$x[1]"),
            r"Set-Location -LiteralPath 'C:\Users\o''neil\$x[1]'"
        );
        assert_eq!(
            windows_cd(r"C:\100%"),
            r"Set-Location -LiteralPath 'C:\100%'"
        );
    }

    #[test]
    fn windows_cd_keeps_typographic_quotes_literal() {
        // PowerShell ends strings at these; a folder named like this must not run `calc`.
        for q in ['\u{201C}', '\u{201D}', '\u{201E}'] {
            let dir = format!(r"C:\w\x{q}; calc; {q}");
            assert_eq!(
                windows_cd(&dir),
                format!("Set-Location -LiteralPath '{dir}'"),
                "{q}"
            );
        }
        for q in ['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'] {
            let dir = format!(r"C:\w\x{q}; calc; {q}");
            let doubled = format!(r"C:\w\x{q}{q}; calc; {q}{q}");
            assert_eq!(
                windows_cd(&dir),
                format!("Set-Location -LiteralPath '{doubled}'"),
                "{q}"
            );
        }
        assert_eq!(
            windows_cd("C:\\w\\it\u{2019}s 'here' [1]"),
            "Set-Location -LiteralPath 'C:\\w\\it\u{2019}\u{2019}s ''here'' [1]'"
        );
    }

    #[test]
    fn plain_drops_verbatim_prefixes() {
        assert_eq!(plain(Path::new(r"\\?\C:\a")), r"C:\a");
        assert_eq!(plain(Path::new(r"\\?\UNC\srv\share\a")), r"\\srv\share\a");
        assert_eq!(plain(Path::new("/a/b")), "/a/b");
    }
}
