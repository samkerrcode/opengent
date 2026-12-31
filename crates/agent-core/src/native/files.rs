//! The file tools (`search_files` is in `search`, `run_command` in `command`). Each takes the
//! run's `Roots` and the model's arguments and returns text for the model; every path goes
//! through `paths::Roots::resolve`.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::paths::{display_of, open_read, Access, PathResult, Resolved, Roots};
use super::preview::{self, Format};
use crate::config::is_link_or_reparse;
use crate::domain::ToolAccess;

/// Lines `read_file` returns when no `limit` is given (and at most).
pub(crate) const DEFAULT_READ_LINES: usize = 2_000;
/// The tools whose permissions `search_files` follows (`super::policy_fallback`).
pub(crate) const READ_FILE: &str = "read_file";
pub(crate) const LIST_FILES: &str = "list_files";
/// Its permission also covers the `data_file` of a chart (`BuiltinHost::policy_for_call`).
pub(super) const PREVIEW_DATA: &str = "preview_data";
/// Files `read_file` and `edit_file` will open (and `search_files` searches).
pub(crate) const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;
/// Largest file `write_file` writes and `edit_file` edits.
pub(crate) const MAX_WRITE_BYTES: usize = 2 * 1024 * 1024;
/// Largest file `preview_data` reads.
pub(crate) const MAX_PREVIEW_BYTES: u64 = 5 * 1024 * 1024;
/// Entries one `list_files` call returns.
pub(crate) const MAX_LIST_ENTRIES: usize = 500;
const DEFAULT_LIST_DEPTH: u64 = 2;
const MAX_LIST_DEPTH: u64 = 6;

#[derive(Clone, Copy)]
pub(crate) struct ToolDef {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub access: ToolAccess,
    pub parameters: fn() -> Value,
}

const PATH_HELP: &str = "Relative path: `notes.txt` is in the chat workspace, `@folder/...` \
    is in a granted folder. Absolute paths, `..` and `~` are rejected.";

pub(crate) const TOOLS: [ToolDef; 5] = [
    ToolDef {
        name: READ_FILE,
        title: "Read file",
        description: "Read a UTF-8 text file from the chat workspace or a granted folder. \
            Returns up to 2000 lines; use `offset` and `limit` to page through longer files.",
        access: ToolAccess::ReadOnly,
        parameters: || {
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": PATH_HELP },
                    "offset": { "type": "integer", "minimum": 1, "description": "First line to return (1-based, default 1)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": DEFAULT_READ_LINES, "description": "Maximum lines to return (default 2000)." }
                },
                "required": ["path"]
            })
        },
    },
    ToolDef {
        name: LIST_FILES,
        title: "List files",
        description: "List files and folders in the chat workspace (the default) or a granted \
            folder. At the workspace root, granted folders are listed as `@name/`. Symlinks are \
            shown but not followed.",
        access: ToolAccess::ReadOnly,
        parameters: || {
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Folder to list (default: the workspace root). Same rules as other paths: relative, or `@folder/...`." },
                    "depth": { "type": "integer", "minimum": 1, "maximum": MAX_LIST_DEPTH, "description": "How many levels to descend (default 2)." }
                }
            })
        },
    },
    ToolDef {
        name: PREVIEW_DATA,
        title: "Preview data",
        description: "Summarize a CSV, TSV, JSON array or JSON Lines file (up to 5 MB): columns \
            with inferred types, the row count and the first 5 rows.",
        access: ToolAccess::ReadOnly,
        parameters: || {
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": PATH_HELP }
                },
                "required": ["path"]
            })
        },
    },
    ToolDef {
        name: "write_file",
        title: "Write file",
        description: "Create or overwrite a UTF-8 text file (up to 2 MiB) in the chat workspace \
            or a read-write granted folder. Missing parent folders are created.",
        access: ToolAccess::Modify,
        parameters: || {
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": PATH_HELP },
                    "content": { "type": "string", "description": "The complete new file content." }
                },
                "required": ["path", "content"]
            })
        },
    },
    ToolDef {
        name: "edit_file",
        title: "Edit file",
        description: "Replace exact text in a UTF-8 file (up to 2 MiB) in the chat workspace or \
            a read-write granted folder. `old_string` must match exactly once unless \
            `replace_all` is true; read the file first and include enough context to make it \
            unique.",
        access: ToolAccess::Modify,
        parameters: || {
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": PATH_HELP },
                    "old_string": { "type": "string", "description": "Exact text to replace." },
                    "new_string": { "type": "string", "description": "Replacement text." },
                    "replace_all": { "type": "boolean", "description": "Replace every occurrence (default false)." }
                },
                "required": ["path", "old_string", "new_string"]
            })
        },
    },
];

/// Runs `tool`. `result_cap` bounds the characters returned. `Err` texts are tool errors.
pub(crate) fn run(
    roots: &Roots,
    tool: &str,
    args: &Value,
    result_cap: usize,
    cancel: &CancellationToken,
) -> PathResult<String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    match tool {
        READ_FILE => read_file(roots, args, result_cap, cancel),
        super::search::SEARCH_FILES => super::search::run(roots, args, result_cap, cancel),
        LIST_FILES => list_files(roots, args, cancel),
        PREVIEW_DATA => preview_data(roots, args),
        "write_file" => write_file(roots, args, cancel),
        "edit_file" => edit_file(roots, args, cancel),
        other => Err(format!("unknown native tool `{other}`")),
    }
}

pub(crate) fn check_cancel(cancel: &CancellationToken) -> PathResult<()> {
    if cancel.is_cancelled() {
        Err("cancelled".into())
    } else {
        Ok(())
    }
}

fn str_arg<'a>(args: &'a Value, key: &str) -> PathResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("`{key}` is required and must be a string"))
}

fn uint_arg(args: &Value, key: &str) -> PathResult<Option<u64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|n| *n >= 1)
            .map(Some)
            .ok_or_else(|| format!("`{key}` must be a positive integer")),
    }
}

pub(crate) fn size_text(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

/// Opens a file for reading within `max` bytes.
fn open_bounded(r: &Resolved<'_>, max: u64) -> PathResult<(std::fs::File, u64)> {
    let file = open_read(r)?;
    let len = file
        .metadata()
        .map_err(|_| format!("`{}` can't be read", r.display))?
        .len();
    if len > max {
        return Err(format!(
            "`{}` is {}; the limit is {}",
            r.display,
            size_text(len),
            size_text(max)
        ));
    }
    Ok((file, len))
}

/// The whole file as UTF-8 text.
pub(crate) fn read_text(r: &Resolved<'_>, max: u64) -> PathResult<String> {
    let (file, len) = open_bounded(r, max)?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("`{}` can't be read", r.display))?;
    String::from_utf8(bytes).map_err(|_| not_text(r, len))
}

fn not_text(r: &Resolved<'_>, len: u64) -> String {
    format!(
        "`{}` is a binary or non-UTF-8 file ({}); only UTF-8 text can be read",
        r.display,
        size_text(len)
    )
}

fn read_file(
    roots: &Roots,
    args: &Value,
    cap: usize,
    cancel: &CancellationToken,
) -> PathResult<String> {
    let r = roots.resolve(str_arg(args, "path")?, Access::Read)?;
    let offset = uint_arg(args, "offset")?.unwrap_or(1) as usize;
    let limit = (uint_arg(args, "limit")?.unwrap_or(DEFAULT_READ_LINES as u64) as usize)
        .clamp(1, DEFAULT_READ_LINES);
    let (file, len) = open_bounded(&r, MAX_READ_BYTES)?;
    if len == 0 {
        return Ok(format!("(`{}` is empty)", r.display));
    }
    // Room for the trailing note.
    let budget = cap.saturating_sub(200).max(1_000);
    let mut out = String::new();
    let mut reader = BufReader::new(file.take(MAX_READ_BYTES));
    let mut line = Vec::new();
    let (mut n, mut last_shown, mut cut, mut chars) = (0usize, 0usize, false, 0usize);
    // The length of a first line too long for the budget, of which only the start is shown.
    let mut partial: Option<usize> = None;
    loop {
        check_cancel(cancel)?;
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|_| format!("`{}` can't be read", r.display))?;
        if read == 0 {
            break;
        }
        if line.contains(&0) {
            return Err(not_text(&r, len));
        }
        let text = std::str::from_utf8(&line).map_err(|_| not_text(&r, len))?;
        n += 1;
        if n < offset || cut {
            continue;
        }
        let len = text.chars().count();
        if n >= offset + limit || chars + len > budget {
            if n == offset {
                // One line longer than the whole budget (minified JSON, a one-line CSV):
                // show its start rather than nothing.
                out.extend(text.chars().take(budget));
                partial = Some(text.trim_end_matches(['\n', '\r']).chars().count());
                last_shown = n;
            }
            cut = true;
            continue;
        }
        chars += len;
        out.push_str(text);
        last_shown = n;
    }
    if offset > n {
        return Err(format!(
            "`{}` has {n} line(s); offset {offset} is past the end",
            r.display
        ));
    }
    if partial.is_some() || offset > 1 || last_shown < n {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        match partial {
            Some(len) => out.push_str(&format!(
                "[Line {offset} of `{}` is {len} characters long; showing its first {budget}. \
                 read_file can't show the rest of this line.",
                r.display
            )),
            None => out.push_str(&format!(
                "[Showing lines {offset}–{last_shown} of {n} in `{}`.",
                r.display
            )),
        }
        if last_shown < n {
            out.push_str(&format!(
                " Call read_file with offset={} to continue.",
                last_shown + 1
            ));
        }
        out.push(']');
    }
    Ok(out)
}

fn list_files(roots: &Roots, args: &Value, cancel: &CancellationToken) -> PathResult<String> {
    let input = match args.get("path") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("`path` must be a string".into()),
    };
    let depth = uint_arg(args, "depth")?
        .unwrap_or(DEFAULT_LIST_DEPTH)
        .min(MAX_LIST_DEPTH);
    let r = roots.resolve(input, Access::Read)?;
    if !std::fs::metadata(&r.path).is_ok_and(|m| m.is_dir()) {
        return Err(format!("`{}` is not a folder", r.display));
    }
    let mut lines = Vec::new();
    let mut truncated = false;
    let mut budget = MAX_LIST_ENTRIES;
    walk(
        &r,
        &r.path,
        depth,
        &mut lines,
        &mut budget,
        &mut truncated,
        cancel,
    )?;
    let mut out = format!("Contents of `{}`:", r.display);
    if lines.is_empty() {
        out.push_str("\n(empty)");
    }
    for l in &lines {
        out.push('\n');
        out.push_str(l);
    }
    if truncated {
        out.push_str(&format!(
            "\n[Stopped at {MAX_LIST_ENTRIES} entries; list a subfolder or use a smaller depth.]"
        ));
    }
    if r.root.alias.is_none() && r.is_root() && !roots.folders.is_empty() {
        out.push_str("\n\nGranted folders:");
        for f in &roots.folders {
            out.push_str(&format!(
                "\n@{}/ ({})",
                f.alias.as_deref().unwrap_or(""),
                if f.writable {
                    "read-write"
                } else {
                    "read-only"
                }
            ));
        }
    }
    Ok(out)
}

/// Depth-first traversal bounded by the global output budget. At most the remaining number
/// of entries is collected from any directory before sorting, so one huge directory cannot
/// make the call allocate or sort its full contents; the sorted result is explicitly a
/// partial sample when the budget closes early.
fn walk(
    r: &Resolved<'_>,
    dir: &Path,
    depth: u64,
    out: &mut Vec<String>,
    budget: &mut usize,
    truncated: &mut bool,
    cancel: &CancellationToken,
) -> PathResult<()> {
    check_cancel(cancel)?;
    if *budget == 0 {
        *truncated = true;
        return Ok(());
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let mut sample = Vec::new();
    for entry in entries {
        check_cancel(cancel)?;
        if sample.len() >= *budget {
            *truncated = true;
            break;
        }
        if let Ok(entry) = entry {
            sample.push(entry);
        }
    }
    sample.sort_by_key(|e| e.file_name());
    for e in sample {
        check_cancel(cancel)?;
        if *budget == 0 {
            *truncated = true;
            return Ok(());
        }
        let path = e.path();
        let shown = display_of(r.root, &path);
        let Ok(meta) = e.metadata() else { continue };
        *budget -= 1;
        if is_link_or_reparse(&meta) {
            out.push(format!("{shown} (symlink)"));
        } else if meta.is_dir() {
            out.push(format!("{shown}/"));
            if depth > 1 {
                if *budget == 0 {
                    *truncated = true;
                    return Ok(());
                }
                walk(r, &path, depth - 1, out, budget, truncated, cancel)?;
            }
        } else {
            out.push(format!("{shown} ({})", size_text(meta.len())));
        }
    }
    Ok(())
}

fn preview_data(roots: &Roots, args: &Value) -> PathResult<String> {
    let r = roots.resolve(str_arg(args, "path")?, Access::Read)?;
    let format = Format::from_name(&r.display).ok_or_else(|| {
        format!(
            "`{}`: preview_data reads .csv, .tsv, .json and .jsonl files",
            r.display
        )
    })?;
    let text = read_text(&r, MAX_PREVIEW_BYTES)?;
    let p = preview::preview(&text, format).map_err(|e| format!("`{}`: {e}", r.display))?;
    Ok(format!("Preview of `{}`\n{}", r.display, p.render()))
}

/// Copies a replaced file's macOS access-control list onto its staged replacement. POSIX
/// permission bits are applied separately; this is the metadata they do not represent.
#[cfg(target_os = "macos")]
fn copy_acl_for_replacement(source: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let source = std::ffi::CString::new(source.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("path contains NUL"))?;
    let dest = std::ffi::CString::new(dest.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("path contains NUL"))?;
    let flags = libc::COPYFILE_ACL | libc::COPYFILE_NOFOLLOW;
    let result =
        unsafe { libc::copyfile(source.as_ptr(), dest.as_ptr(), std::ptr::null_mut(), flags) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Replaces the file at `r` with `content` through a temp file in the same folder. The temp
/// file is owner-only from creation. When it replaces an existing file, what carries over is:
/// the permission bits on Unix, plus the ACL on macOS; the read-only attribute on Windows.
/// Windows ACLs and Linux ACLs/extended attributes are not carried over: the replacement
/// gets what the folder gives new files.
fn write_atomic(r: &Resolved<'_>, content: &str, cancel: &CancellationToken) -> PathResult<()> {
    let fail = |what: &str| format!("`{}` couldn't be {what}", r.display);
    let parent = r.path.parent().ok_or_else(|| fail("written"))?;
    std::fs::create_dir_all(parent).map_err(|_| fail("created (its folder couldn't be made)"))?;
    let name = r
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let target = std::fs::symlink_metadata(&r.path)
        .ok()
        .filter(|m| m.is_file());

    #[cfg(unix)]
    let target_mode = target.as_ref().map(|m| {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o777
    });
    #[cfg(windows)]
    let target_readonly = target.as_ref().is_some_and(|m| m.permissions().readonly());

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let written = (|| -> std::io::Result<()> {
        let mut file = options.open(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if let Some(mode) = target_mode {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(target_os = "macos")]
        if target.is_some() {
            copy_acl_for_replacement(&r.path, &tmp)?;
        }
        if cancel.is_cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "cancelled",
            ));
        }
        #[cfg(windows)]
        if target_readonly {
            // Windows refuses to rename over a read-only file: clear the attribute for the
            // swap and set it on the replacement afterwards (or back on the original).
            set_readonly(&r.path, false)?;
            let renamed = std::fs::rename(&tmp, &r.path);
            let restored = set_readonly(&r.path, true);
            renamed?;
            if let Err(e) = restored {
                tracing::warn!(error = %e, "couldn't mark a replaced file read-only again");
            }
            return Ok(());
        }
        std::fs::rename(&tmp, &r.path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        if e.kind() == std::io::ErrorKind::Interrupted {
            return Err("cancelled".into());
        }
        return Err(fail("written"));
    }
    Ok(())
}

#[cfg(windows)]
fn set_readonly(path: &Path, readonly: bool) -> std::io::Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_readonly(readonly);
    std::fs::set_permissions(path, permissions)
}

fn write_file(roots: &Roots, args: &Value, cancel: &CancellationToken) -> PathResult<String> {
    let r = roots.resolve(str_arg(args, "path")?, Access::Write)?;
    let content = str_arg(args, "content")?;
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "the content is {}; write_file writes at most {}",
            size_text(content.len() as u64),
            size_text(MAX_WRITE_BYTES as u64)
        ));
    }
    let existed = match std::fs::symlink_metadata(&r.path) {
        Ok(m) if m.is_dir() => return Err(format!("`{}` is a folder", r.display)),
        Ok(_) => true,
        Err(_) => false,
    };
    check_cancel(cancel)?;
    write_atomic(&r, content, cancel)?;
    Ok(format!(
        "{} `{}` ({}).",
        if existed { "Replaced" } else { "Created" },
        r.display,
        size_text(content.len() as u64)
    ))
}

/// Exact output length of replacing `count` non-overlapping occurrences, or `None` on
/// arithmetic overflow. Checked here so `replace_all` cannot allocate a huge string merely
/// to discover that it crosses the file-size limit.
fn edited_len(text_len: usize, old_len: usize, new_len: usize, count: usize) -> Option<usize> {
    if new_len >= old_len {
        text_len.checked_add((new_len - old_len).checked_mul(count)?)
    } else {
        text_len.checked_sub((old_len - new_len).checked_mul(count)?)
    }
}

fn edit_file(roots: &Roots, args: &Value, cancel: &CancellationToken) -> PathResult<String> {
    let r = roots.resolve(str_arg(args, "path")?, Access::Write)?;
    let old = str_arg(args, "old_string")?;
    let new = str_arg(args, "new_string")?;
    let all = args
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if old.is_empty() {
        return Err("`old_string` must not be empty".into());
    }
    if old == new {
        return Err("`old_string` and `new_string` are the same".into());
    }
    let text = read_text(&r, MAX_WRITE_BYTES as u64)?;
    let count = text.matches(old).count();
    match count {
        0 => {
            return Err(format!(
                "`old_string` was not found in `{}`; read the file and copy the text exactly",
                r.display
            ))
        }
        n if n > 1 && !all => {
            return Err(format!(
                "`old_string` occurs {n} times in `{}`; add surrounding context to make it unique or set replace_all",
                r.display
            ))
        }
        _ => {}
    }
    let replacements = if all { count } else { 1 };
    let next_len = edited_len(text.len(), old.len(), new.len(), replacements);
    match next_len {
        Some(len) if len > MAX_WRITE_BYTES => {
            return Err(format!(
                "the edited file would be {}; the limit is {}",
                size_text(len as u64),
                size_text(MAX_WRITE_BYTES as u64)
            ))
        }
        None => {
            return Err(format!(
                "the edited file would exceed the limit of {}",
                size_text(MAX_WRITE_BYTES as u64)
            ))
        }
        _ => {}
    }
    let next = if all {
        text.replace(old, new)
    } else {
        text.replacen(old, new, 1)
    };
    check_cancel(cancel)?;
    write_atomic(&r, &next, cancel)?;
    Ok(format!(
        "Replaced {} occurrence(s) in `{}`.",
        if all { count } else { 1 },
        r.display
    ))
}

#[cfg(test)]
mod tests {
    use super::super::paths::tests::tree;
    use super::*;

    fn call(roots: &Roots, tool: &str, args: Value) -> PathResult<String> {
        run(roots, tool, &args, 40_000, &CancellationToken::new())
    }

    #[test]
    fn read_file_pages_and_rejects_binary() {
        let t = tree();
        let ws = t.base.join("ws");
        let body: String = (1..=2_500).map(|i| format!("line {i}\n")).collect();
        std::fs::write(ws.join("long.txt"), &body).unwrap();
        let first = call(&t.roots, "read_file", json!({ "path": "long.txt" })).unwrap();
        assert!(first.starts_with("line 1\n"));
        assert!(first.contains("Showing lines 1–2000 of 2500"));
        assert!(first.contains("offset=2001"));
        let rest = call(
            &t.roots,
            "read_file",
            json!({ "path": "long.txt", "offset": 2001, "limit": 10 }),
        )
        .unwrap();
        assert!(rest.starts_with("line 2001\n") && rest.contains("2001–2010 of 2500"));
        assert_eq!(
            call(&t.roots, "read_file", json!({ "path": "a.txt" })).unwrap(),
            "a",
            "a whole file comes back as is"
        );
        assert!(call(
            &t.roots,
            "read_file",
            json!({ "path": "long.txt", "offset": 9999 })
        )
        .is_err());
        std::fs::write(ws.join("bin.dat"), [0u8, 159, 146, 150]).unwrap();
        let e = call(&t.roots, "read_file", json!({ "path": "bin.dat" })).unwrap_err();
        assert!(e.contains("binary") && e.contains("4 B"), "{e}");
        let capped = run(
            &t.roots,
            "read_file",
            &json!({ "path": "long.txt" }),
            2_000,
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(capped.chars().count() < 2_000 && capped.contains("continue"));
        assert!(call(&t.roots, "read_file", json!({})).is_err());

        // A line longer than the whole result budget (1,800 characters at this cap).
        std::fs::write(
            ws.join("minified.json"),
            format!("{}\nnext\n", "x".repeat(5_000)),
        )
        .unwrap();
        let wide = run(
            &t.roots,
            "read_file",
            &json!({ "path": "minified.json" }),
            2_000,
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(
            wide.starts_with(&"x".repeat(1_800)),
            "the line's start is shown"
        );
        assert!(!wide.starts_with(&"x".repeat(1_801)), "cut at the budget");
        assert!(
            wide.contains("5000 characters long") && wide.contains("offset=2"),
            "{wide}"
        );
    }

    #[test]
    fn list_files_is_bounded_and_shows_folders() {
        let t = tree();
        let ws = t.base.join("ws");
        std::fs::create_dir_all(ws.join("many")).unwrap();
        for i in 0..600 {
            std::fs::write(ws.join(format!("many/f{i:03}")), "").unwrap();
        }
        let out = call(&t.roots, "list_files", json!({})).unwrap();
        assert!(out.contains("a.txt (1 B)") && out.contains("many/f000"));
        assert!(out.contains("Stopped at 500"));
        assert!(out.contains("@ro/ (read-only)") && out.contains("@rw/ (read-write)"));
        let top = call(&t.roots, "list_files", json!({ "depth": 1 })).unwrap();
        assert!(top.contains("\nsub/") && top.contains("\nmany/") && !top.contains("f000"));
        let ro = call(&t.roots, "list_files", json!({ "path": "@ro" })).unwrap();
        assert!(ro.contains("@ro/r.txt") && !ro.contains("Granted folders"));
        assert!(call(&t.roots, "list_files", json!({ "path": "a.txt" })).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(t.base.join("out"), ws.join("sub/link")).unwrap();
            let out = call(&t.roots, "list_files", json!({ "path": "sub" })).unwrap();
            assert!(out.contains("sub/link (symlink)") && !out.contains("secret"));
        }
    }

    #[test]
    fn write_and_edit_stay_bounded_and_respect_read_only_folders() {
        let t = tree();
        let out = call(
            &t.roots,
            "write_file",
            json!({ "path": "new/dir/x.txt", "content": "hello world" }),
        )
        .unwrap();
        assert!(out.starts_with("Created"));
        let written = t.base.join("ws/new/dir/x.txt");
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "hello world");
        let big = "x".repeat(MAX_WRITE_BYTES + 1);
        assert!(call(
            &t.roots,
            "write_file",
            json!({ "path": "big.txt", "content": big })
        )
        .is_err());
        assert!(call(
            &t.roots,
            "write_file",
            json!({ "path": "@ro/r.txt", "content": "" })
        )
        .is_err());
        assert!(call(
            &t.roots,
            "write_file",
            json!({ "path": "sub", "content": "" })
        )
        .is_err());

        let edit = |args: Value| call(&t.roots, "edit_file", args);
        assert!(
            edit(json!({ "path": "new/dir/x.txt", "old_string": "nope", "new_string": "y" }))
                .is_err()
        );
        std::fs::write(&written, "a a a").unwrap();
        let e = edit(json!({ "path": "new/dir/x.txt", "old_string": "a", "new_string": "b" }))
            .unwrap_err();
        assert!(e.contains("3 times"));
        edit(json!({ "path": "new/dir/x.txt", "old_string": "a", "new_string": "b", "replace_all": true }))
            .unwrap();
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "b b b");
        edit(json!({ "path": "new/dir/x.txt", "old_string": "b b", "new_string": "c" })).unwrap();
        assert_eq!(std::fs::read_to_string(&written).unwrap(), "c b");
        assert!(
            edit(json!({ "path": "@ro/r.txt", "old_string": "r", "new_string": "s" })).is_err()
        );
        assert!(
            edit(json!({ "path": "new/dir/x.txt", "old_string": "", "new_string": "s" })).is_err()
        );
        let leftovers = std::fs::read_dir(t.base.join("ws/new/dir"))
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_replacement_preserves_permissions_and_starts_restrictive() {
        use std::os::unix::fs::PermissionsExt;
        let t = tree();
        let target = t.base.join("ws/script.sh");
        std::fs::write(&target, "echo old\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o750)).unwrap();
        call(
            &t.roots,
            "edit_file",
            json!({ "path": "script.sh", "old_string": "old", "new_string": "new" }),
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o750,
            "the executable and owner-only bits survived replacement"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "echo new\n");

        call(
            &t.roots,
            "write_file",
            json!({ "path": "fresh.txt", "content": "new" }),
        )
        .unwrap();
        assert_eq!(
            std::fs::metadata(t.base.join("ws/fresh.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "new replacements are restrictive rather than umask-readable"
        );
    }

    #[test]
    fn replacing_a_read_only_file_keeps_it_read_only() {
        let t = tree();
        let target = t.base.join("ws/locked.txt");
        std::fs::write(&target, "old").unwrap();
        let mut p = std::fs::metadata(&target).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&target, p).unwrap();
        let out = call(
            &t.roots,
            "write_file",
            json!({ "path": "locked.txt", "content": "new" }),
        )
        .unwrap();
        assert!(out.starts_with("Replaced"), "{out}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        let mut p = std::fs::metadata(&target).unwrap().permissions();
        assert!(p.readonly(), "the replacement is still read-only");
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&target, p).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn atomic_replacement_preserves_macos_acls() {
        let t = tree();
        let target = t.base.join("ws/acl.txt");
        std::fs::write(&target, "old").unwrap();
        let status = std::process::Command::new("chmod")
            .args(["+a", "everyone deny write"])
            .arg(&target)
            .status()
            .unwrap();
        assert!(status.success());
        call(
            &t.roots,
            "edit_file",
            json!({ "path": "acl.txt", "old_string": "old", "new_string": "new" }),
        )
        .unwrap();
        let listing = std::process::Command::new("ls")
            .arg("-le")
            .arg(&target)
            .output()
            .unwrap();
        assert!(listing.status.success());
        let text = String::from_utf8(listing.stdout).unwrap();
        assert!(text.contains("everyone deny write"), "{text}");
    }

    #[test]
    fn edit_size_is_rejected_before_expanding_and_cancelled_writes_do_not_commit() {
        let t = tree();
        let target = t.base.join("ws/repeat.txt");
        let original = "a".repeat(1_024);
        std::fs::write(&target, &original).unwrap();
        let huge_replacement = "x".repeat(3 * 1024 * 1024);
        let err = call(
            &t.roots,
            "edit_file",
            json!({
                "path": "repeat.txt",
                "old_string": "a",
                "new_string": huge_replacement,
                "replace_all": true,
            }),
        )
        .unwrap_err();
        assert!(err.contains("the limit is"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), original);
        assert_eq!(edited_len(usize::MAX - 10, 1, 10, 2), None);

        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            run(
                &t.roots,
                "write_file",
                &json!({ "path": "cancelled.txt", "content": "x" }),
                40_000,
                &cancel,
            )
            .unwrap_err(),
            "cancelled"
        );
        assert!(!t.base.join("ws/cancelled.txt").exists());
    }

    #[test]
    fn preview_data_reads_tables_only() {
        let t = tree();
        std::fs::write(t.base.join("ws/d.csv"), "a,b\n1,x\n2,y\n").unwrap();
        let out = call(&t.roots, "preview_data", json!({ "path": "d.csv" })).unwrap();
        assert!(out.contains("Rows: 2") && out.contains("- a (integer)"));
        assert!(call(&t.roots, "preview_data", json!({ "path": "a.txt" })).is_err());
    }

    #[test]
    fn definitions_are_well_formed() {
        for t in &super::super::TOOLS {
            let p = (t.parameters)();
            assert_eq!(p["type"], "object", "{}", t.name);
            assert!(super::super::RESERVED_TOOL_NAMES.contains(&t.name));
        }
        use super::super::def;
        assert!(def("read_file").is_some() && def("run_command").is_some());
        assert!(def("show_chart").is_none());
        assert!(def("search_files").is_some());
        assert_eq!(super::super::TOOLS.len(), TOOLS.len() + 2);
    }
}
