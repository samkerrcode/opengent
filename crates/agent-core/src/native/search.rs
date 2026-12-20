//! `search_files`: lines of text in files, or files by name, in the chat workspace or a
//! granted folder. Read-only. The named `path` goes through `Roots::resolve`; everything
//! under a folder is found by this module's own walk, which never follows symlinks or
//! reparse points, skips hidden entries (`.git` included) and, unless asked, what
//! `.gitignore` files inside the workspace or folder exclude, and opens each file through
//! `open_read`'s re-checks. Matching is line by line on the linear-time `regex` engine.
//!
//! Every call is bounded (`Limits`): results, output, directory entries, bytes and time. Hitting
//! a bound makes the search *incomplete*, and the result's first line says so: history keeps
//! only the start of an old result.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs::DirEntry;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use globset::{GlobBuilder, GlobMatcher};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::Match;
use regex::{Regex, RegexBuilder};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::files::{check_cancel, size_text, ToolDef, MAX_READ_BYTES};
use super::paths::{display_of, is_git_name, open_read, Access, PathResult, Resolved, Root, Roots};
use crate::config::is_link_or_reparse;
use crate::domain::ToolAccess;

pub(crate) const SEARCH_FILES: &str = "search_files";

/// Results (matching lines in `content`, files otherwise) when `max_results` isn't given.
const DEFAULT_RESULTS: u64 = 50;
const MAX_RESULTS: u64 = 200;
const MAX_CONTEXT_LINES: u64 = 5;
/// Characters shown of one line; a longer one is clipped around its match.
const LINE_CHARS: usize = 500;
/// Longest `pattern` or `glob`, in characters.
const MAX_PATTERN_CHARS: usize = 1_024;
/// Compiled size of a pattern (`RegexBuilder::size_limit`), and of its lazy DFA's cache.
const REGEX_SIZE: usize = 2 * 1024 * 1024;
/// Bytes at the start of a file checked for a NUL (binary).
const SNIFF_BYTES: usize = 8 * 1024;
/// A `.gitignore` larger than this isn't read: its rules don't apply.
const MAX_IGNORE_FILE_BYTES: u64 = 1024 * 1024;
/// Lines between cancellation and time checks while a file is scanned.
const CHECK_EVERY: u64 = 256;
/// Characters kept for the summary lines when the body's budget is set.
const HEADER_RESERVE: usize = 500;

/// What one call may use. Hitting any of these makes the search incomplete.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Characters of output; the run's result cap may lower it.
    pub output: usize,
    /// Largest file searched (`read_file`'s limit): larger ones are skipped and counted.
    pub file_bytes: u64,
    /// Bytes read across all files.
    pub bytes: u64,
    /// Directory entries read.
    pub entries: usize,
    pub time: Duration,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        output: 8_000,
        file_bytes: MAX_READ_BYTES,
        bytes: 64 * 1024 * 1024,
        entries: 25_000,
        time: Duration::from_secs(5),
    };
}

pub(crate) const TOOL: ToolDef = ToolDef {
    name: SEARCH_FILES,
    title: "Search files",
    description: "Find text in files, or files by name, in the workspace or a granted folder. \
        Skips hidden, binary and git-ignored files unless named in `path`. Line numbers fit \
        read_file's `offset`.",
    access: ToolAccess::ReadOnly,
    parameters: || {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Text to find: literal unless `regex`, any case unless `case_sensitive`." },
                "glob": { "type": "string", "description": "Only these files: a name (`*.{ts,tsx}`) or, with `/`, a path under `path` (`src/**/*.rs`). Alone, lists them." },
                "path": { "type": "string", "description": "File or folder; default the workspace root. Relative, or `@folder/...`." },
                "regex": { "type": "boolean", "description": "Rust regex syntax." },
                "case_sensitive": { "type": "boolean" },
                "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"], "description": "count: matching lines per file." },
                "context_lines": { "type": "integer", "maximum": MAX_CONTEXT_LINES, "description": "Lines around each match." },
                "max_results": { "type": "integer", "maximum": MAX_RESULTS, "description": "Lines (content) or files; default 50." },
                "include_ignored": { "type": "boolean" }
            }
        })
    },
};

/// Runs one `search_files` call. `result_cap` bounds the characters returned.
pub(crate) fn run(
    roots: &Roots,
    args: &Value,
    result_cap: usize,
    cancel: &CancellationToken,
) -> PathResult<String> {
    run_with(roots, args, result_cap, cancel, Limits::DEFAULT)
}

pub(crate) fn run_with(
    roots: &Roots,
    args: &Value,
    result_cap: usize,
    cancel: &CancellationToken,
    limits: Limits,
) -> PathResult<String> {
    let query = parse(args)?;
    let r = roots.resolve(&query.path, Access::Read)?;
    let meta = std::fs::metadata(&r.path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("`{}` doesn't exist", r.display),
        _ => format!("`{}` can't be read", r.display),
    })?;
    let mut search = Search::new(&query, r.root, limits, result_cap, cancel);
    if meta.is_dir() {
        search.walk(&r)?;
    } else if meta.is_file() {
        search.one_file(&r, meta.len())?;
    } else {
        return Err(format!("`{}` is not a file or folder", r.display));
    }
    Ok(search.render(&r.display))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Matching lines, grouped by file.
    Content,
    /// Paths of files with a match.
    Files,
    /// Matching lines per file.
    Count,
}

struct Query {
    /// `None`: list the files `glob` matches, without opening them.
    pattern: Option<Regex>,
    glob: Option<NameGlob>,
    path: String,
    mode: Mode,
    context: usize,
    max_results: usize,
    include_ignored: bool,
}

/// A `glob` argument: matched against a file's name, or with a `/`, its path under the
/// searched folder. Case is ignored, as macOS's and Windows' file systems do by default.
struct NameGlob {
    matcher: GlobMatcher,
    by_path: bool,
}

impl NameGlob {
    fn new(text: &str) -> PathResult<Self> {
        if text.contains('\\') {
            return Err(format!(
                "`glob` separates folders with `/`; `\\` isn't supported (try `{}`)",
                text.replace('\\', "/")
            ));
        }
        if text.chars().count() > MAX_PATTERN_CHARS {
            return Err(format!(
                "`glob` is longer than {MAX_PATTERN_CHARS} characters"
            ));
        }
        let mut glob = text
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_owned();
        if glob.ends_with('/') {
            glob.push_str("**");
        }
        if glob.is_empty() {
            return Err("`glob` matches no file names".into());
        }
        let matcher = GlobBuilder::new(&glob)
            .case_insensitive(true)
            .literal_separator(true)
            .backslash_escape(false)
            .build()
            .map_err(|e| format!("`glob` isn't valid: {e}"))?
            .compile_matcher();
        Ok(Self {
            matcher,
            by_path: glob.contains('/'),
        })
    }

    fn matches(&self, rel: &str, name: &str) -> bool {
        self.matcher.is_match(if self.by_path { rel } else { name })
    }
}

fn string_arg<'a>(args: &'a Value, key: &str) -> PathResult<Option<&'a str>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

fn bool_arg(args: &Value, key: &str) -> PathResult<bool> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("`{key}` must be true or false")),
    }
}

fn int_arg(args: &Value, key: &str, default: u64, min: u64, max: u64) -> PathResult<u64> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| format!("`{key}` must be a whole number from {min} to {max}")),
    }
}

fn parse(args: &Value) -> PathResult<Query> {
    let pattern = string_arg(args, "pattern")?.filter(|p| !p.is_empty());
    let glob = string_arg(args, "glob")?
        .map(str::trim)
        .filter(|g| !g.is_empty());
    if pattern.is_none() && glob.is_none() {
        return Err("give `pattern` (text to find), `glob` (files to list), or both".into());
    }
    let regex = bool_arg(args, "regex")?;
    let case_sensitive = bool_arg(args, "case_sensitive")?;
    let mode = match string_arg(args, "output_mode")? {
        None | Some("content") => Mode::Content,
        Some("files_with_matches") => Mode::Files,
        Some("count") => Mode::Count,
        Some(other) => {
            return Err(format!(
                "`output_mode` must be `content`, `files_with_matches` or `count`, not `{other}`"
            ))
        }
    };
    let context = int_arg(args, "context_lines", 0, 0, MAX_CONTEXT_LINES)? as usize;
    let max_results = int_arg(args, "max_results", DEFAULT_RESULTS, 1, MAX_RESULTS)? as usize;
    Ok(Query {
        pattern: pattern
            .map(|p| compile(p, regex, case_sensitive))
            .transpose()?,
        glob: glob.map(NameGlob::new).transpose()?,
        path: string_arg(args, "path")?.unwrap_or("").to_owned(),
        mode,
        context,
        max_results,
        include_ignored: bool_arg(args, "include_ignored")?,
    })
}

/// A literal pattern goes through `regex::escape` into the same engine (which has literal
/// fast paths), so there is one code path. Size limits bound what a model's pattern costs.
fn compile(pattern: &str, regex: bool, case_sensitive: bool) -> PathResult<Regex> {
    let chars = pattern.chars().count();
    if chars > MAX_PATTERN_CHARS {
        return Err(format!(
            "`pattern` is {chars} characters long; the limit is {MAX_PATTERN_CHARS}"
        ));
    }
    if !regex && pattern.contains(['\n', '\r']) {
        return Err(
            "`pattern` can't contain a line break: files are searched one line at a time".into(),
        );
    }
    let source = if regex {
        Cow::Borrowed(pattern)
    } else {
        Cow::Owned(regex::escape(pattern))
    };
    RegexBuilder::new(&source)
        .case_insensitive(!case_sensitive)
        .size_limit(REGEX_SIZE)
        .dfa_size_limit(REGEX_SIZE)
        .build()
        .map_err(|e| match e {
            regex::Error::CompiledTooBig(_) => {
                "`pattern` is too complex to search with; use fewer or smaller repetitions".into()
            }
            e => format!(
                "`pattern` isn't a valid regular expression: {e}\nSet `regex` to false to \
                 search for the text as written."
            ),
        })
}

/// Why a search ended before it was complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Results,
    Output,
    Entries,
    Bytes,
    Time,
}

/// Entries the result reports as skipped or not searched.
#[derive(Debug, Default)]
struct Skipped {
    binary: usize,
    not_utf8: usize,
    oversized: usize,
    unreadable: usize,
    hidden: usize,
    ignored: usize,
    links: usize,
}

/// What scanning one file came to.
enum Scan {
    Searched,
    Binary,
    NotUtf8,
    TooLarge,
    Unreadable,
}

/// A folder being walked: its sorted entries still to visit, and its `.gitignore` rules.
struct Frame {
    dir: PathBuf,
    entries: std::vec::IntoIter<DirEntry>,
    ignore: Option<Gitignore>,
}

/// One file's lines in `content` mode, kept apart until the file is done: a file that turns
/// out not to be text is dropped whole.
struct Block {
    text: String,
    chars: usize,
}

impl Block {
    fn new(head: &str) -> Self {
        Self {
            text: head.to_owned(),
            chars: head.chars().count(),
        }
    }

    /// Adds a line if the block stays within `room` characters.
    fn add(&mut self, line: &str, room: usize) -> bool {
        self.add_all(&[line], room)
    }

    /// Adds lines that belong together (a match and the context before it), all or none.
    fn add_all(&mut self, lines: &[impl AsRef<str>], room: usize) -> bool {
        let n: usize = lines.iter().map(|l| l.as_ref().chars().count() + 1).sum();
        if self.chars + n > room {
            return false;
        }
        for line in lines {
            self.text.push('\n');
            self.text.push_str(line.as_ref());
        }
        self.chars += n;
        true
    }
}

struct Search<'a> {
    query: &'a Query,
    root: &'a Root,
    limits: Limits,
    cancel: &'a CancellationToken,
    started: Instant,
    entries_left: usize,
    bytes_left: u64,
    /// The results, after the summary; `budget` is the characters they may take.
    body: String,
    body_chars: usize,
    budget: usize,
    /// Files searched (or, glob-only, files looked at).
    files: usize,
    /// Files with a match (or listed), and matching lines in them.
    hits: usize,
    lines: usize,
    /// The search named one file rather than a folder.
    single: bool,
    stop: Option<Stop>,
    /// A folder's entries weren't all read: the entry budget ran out.
    exhausted: bool,
    skipped: Skipped,
}

impl<'a> Search<'a> {
    fn new(
        query: &'a Query,
        root: &'a Root,
        limits: Limits,
        result_cap: usize,
        cancel: &'a CancellationToken,
    ) -> Self {
        Self {
            query,
            root,
            limits,
            cancel,
            started: Instant::now(),
            entries_left: limits.entries,
            bytes_left: limits.bytes,
            body: String::new(),
            body_chars: 0,
            budget: limits
                .output
                .min(result_cap.saturating_sub(HEADER_RESERVE).max(200)),
            files: 0,
            hits: 0,
            lines: 0,
            single: false,
            stop: None,
            exhausted: false,
            skipped: Skipped::default(),
        }
    }

    /// Every result there is room for is in; what's left only looks for one more, to tell a
    /// complete search from one cut at `max_results`.
    fn full(&self) -> bool {
        match self.query.mode {
            Mode::Content if self.query.pattern.is_some() => self.lines >= self.query.max_results,
            _ => self.hits >= self.query.max_results,
        }
    }

    fn out_of_time(&self) -> bool {
        self.started.elapsed() >= self.limits.time
    }

    /// Room left for a block of `content` results, after the blank line before it.
    fn room(&self) -> usize {
        let gap = if self.body.is_empty() { 0 } else { 2 };
        self.budget.saturating_sub(self.body_chars + gap)
    }

    fn commit(&mut self, block: Block) {
        if !self.body.is_empty() {
            self.body.push_str("\n\n");
            self.body_chars += 2;
        }
        self.body.push_str(&block.text);
        self.body_chars += block.chars;
    }

    /// Adds one line to a list of files; false (and stopped) when it doesn't fit.
    fn push_line(&mut self, line: &str) -> bool {
        let n = line.chars().count() + usize::from(!self.body.is_empty());
        if self.body_chars + n > self.budget {
            self.stop = Some(Stop::Output);
            return false;
        }
        if !self.body.is_empty() {
            self.body.push('\n');
        }
        self.body.push_str(line);
        self.body_chars += n;
        true
    }

    /// A file a glob-only search found.
    fn list(&mut self, display: &str, len: u64) {
        if self.full() {
            self.stop = Some(Stop::Results);
        } else if self.push_line(&format!("{display} ({})", size_text(len))) {
            self.hits += 1;
        }
    }

    /// Searches the file `path` names.
    fn one_file(&mut self, r: &Resolved<'_>, len: u64) -> PathResult<()> {
        self.single = true;
        let name = r
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(glob) = &self.query.glob {
            if !glob.matches(&name, &name) {
                return Err(format!(
                    "`{}` doesn't match `glob`; leave `glob` out to search it",
                    r.display
                ));
            }
        }
        if self.query.pattern.is_none() {
            self.files += 1;
            self.list(&r.display, len);
            return Ok(());
        }
        let limit = self.limits.file_bytes;
        let too_large = |len: u64| {
            format!(
                "`{}` is {}; search_files searches files up to {}",
                r.display,
                size_text(len),
                size_text(limit)
            )
        };
        if len > self.limits.file_bytes {
            return Err(too_large(len));
        }
        match self.scan(r)? {
            Scan::Searched => Ok(()),
            Scan::Binary | Scan::NotUtf8 => Err(format!(
                "`{}` is a binary or non-UTF-8 file ({}); only UTF-8 text can be searched",
                r.display,
                size_text(len)
            )),
            Scan::TooLarge => Err(too_large(len)),
            Scan::Unreadable => Err(format!("`{}` can't be read", r.display)),
        }
    }

    /// Walks the folder `start` depth first, entries sorted by name in each folder.
    fn walk(&mut self, start: &Resolved<'_>) -> PathResult<()> {
        // `.gitignore` files from the workspace's or granted folder's root down to (not
        // including) `start`: never above the root, and no global excludes file.
        let mut outer: Vec<(PathBuf, Gitignore)> = Vec::new();
        if !self.query.include_ignored {
            let rel = start
                .path
                .strip_prefix(&self.root.path)
                .unwrap_or(Path::new(""));
            let mut dir = self.root.path.clone();
            for part in rel.components() {
                if let Some(rules) = self.load_ignore(&dir) {
                    outer.push((dir.clone(), rules));
                }
                dir.push(part);
            }
        }
        let Some(first) = self.open_dir(&start.path)? else {
            return Err(format!("`{}` can't be read", start.display));
        };
        let mut stack = vec![first];
        while self.stop.is_none() {
            let Some(frame) = stack.last_mut() else { break };
            let Some(entry) = frame.entries.next() else {
                stack.pop();
                continue;
            };
            let path = frame.dir.join(entry.file_name());
            check_cancel(self.cancel)?;
            if self.out_of_time() {
                self.stop = Some(Stop::Time);
                break;
            }
            let name = entry.file_name();
            // `.git` is hidden too; `is_git_name` also catches the spellings git reads as it.
            if name.to_string_lossy().starts_with('.') || is_git_name(&name) {
                self.skipped.hidden += 1;
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                self.skipped.unreadable += 1;
                continue;
            };
            if is_link_or_reparse(&meta) {
                self.skipped.links += 1;
                continue;
            }
            let is_dir = meta.is_dir();
            if !is_dir && !meta.is_file() {
                continue; // FIFOs, sockets, devices: nothing to search.
            }
            if ignored(&stack, &outer, &path, is_dir) {
                self.skipped.ignored += 1;
                continue;
            }
            if is_dir {
                if let Some(frame) = self.open_dir(&path)? {
                    stack.push(frame);
                }
                continue;
            }
            if self.query.pattern.is_none() {
                self.files += 1;
            }
            if let Some(glob) = &self.query.glob {
                if !glob.matches(&rel_path(&start.path, &path), &name.to_string_lossy()) {
                    continue;
                }
            }
            self.file(&path, meta.len())?;
        }
        Ok(())
    }

    /// Reads a folder's entries (within the entry budget), sorted, with its `.gitignore`.
    /// `None` when it can't be read.
    fn open_dir(&mut self, dir: &Path) -> PathResult<Option<Frame>> {
        if self.entries_left == 0 {
            self.exhausted = true;
            return Ok(None);
        }
        let Ok(read) = std::fs::read_dir(dir) else {
            self.skipped.unreadable += 1;
            return Ok(None);
        };
        let mut entries = Vec::new();
        for entry in read {
            check_cancel(self.cancel)?;
            if self.entries_left == 0 {
                self.exhausted = true;
                break;
            }
            self.entries_left -= 1;
            match entry {
                Ok(e) => entries.push(e),
                Err(_) => self.skipped.unreadable += 1,
            }
        }
        // What was listed must still be a folder inside the root: one swapped for a link
        // after it was checked would have listed somewhere else.
        if !std::fs::canonicalize(dir).is_ok_and(|c| c.starts_with(&self.root.path)) {
            self.skipped.unreadable += 1;
            return Ok(None);
        }
        entries.sort_by_key(|e| e.file_name());
        let ignore = if self.query.include_ignored {
            None
        } else {
            self.load_ignore(dir)
        };
        Ok(Some(Frame {
            dir: dir.to_path_buf(),
            entries: entries.into_iter(),
            ignore,
        }))
    }

    /// The rules of `dir/.gitignore`, read through the same checks as any file in the root.
    /// Case is ignored, as git does by default on macOS and Windows.
    fn load_ignore(&self, dir: &Path) -> Option<Gitignore> {
        let path = dir.join(".gitignore");
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || is_link_or_reparse(&meta) || meta.len() > MAX_IGNORE_FILE_BYTES {
            return None;
        }
        let r = Resolved {
            root: self.root,
            path,
            display: String::new(),
        };
        let mut bytes = Vec::new();
        open_read(&r)
            .ok()?
            .take(MAX_IGNORE_FILE_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let mut rules = GitignoreBuilder::new(dir);
        rules.case_insensitive(true).ok()?;
        for line in text.trim_start_matches('\u{feff}').lines() {
            // Git skips a pattern it can't read; so does this.
            let _ = rules.add_line(None, line);
        }
        rules.build().ok().filter(|r| !r.is_empty())
    }

    /// A file the walk reached (past the glob).
    fn file(&mut self, path: &Path, len: u64) -> PathResult<()> {
        let display = display_of(self.root, path);
        if self.query.pattern.is_none() {
            self.list(&display, len);
            return Ok(());
        }
        if len > self.limits.file_bytes {
            self.skipped.oversized += 1;
            return Ok(());
        }
        if len > self.bytes_left {
            self.stop = Some(Stop::Bytes);
            return Ok(());
        }
        let r = Resolved {
            root: self.root,
            path: path.to_path_buf(),
            display,
        };
        match self.scan(&r)? {
            Scan::Searched => {}
            Scan::Binary => self.skipped.binary += 1,
            Scan::NotUtf8 => self.skipped.not_utf8 += 1,
            Scan::TooLarge => self.skipped.oversized += 1,
            Scan::Unreadable => self.skipped.unreadable += 1,
        }
        Ok(())
    }

    /// Searches one file line by line, never holding more than one line (and the context
    /// before it). Results are added only once the file is known to be text.
    fn scan(&mut self, r: &Resolved<'_>) -> PathResult<Scan> {
        let Some(regex) = self.query.pattern.as_ref() else {
            return Ok(Scan::Searched);
        };
        let Ok(file) = open_read(r) else {
            return Ok(Scan::Unreadable);
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            return Ok(Scan::Unreadable);
        };
        if len > self.limits.file_bytes {
            return Ok(Scan::TooLarge);
        }
        if len > self.bytes_left {
            self.stop = Some(Stop::Bytes);
            return Ok(Scan::Searched);
        }
        let mut reader = BufReader::with_capacity(64 * 1024, file.take(len));
        let Ok(head) = reader.fill_buf() else {
            return Ok(Scan::Unreadable);
        };
        let sniff = &head[..head.len().min(SNIFF_BYTES)];
        // UTF-16 (Windows PowerShell 5.1 writes it by default) and UTF-32 by their BOM.
        if sniff.starts_with(&[0xFF, 0xFE]) || sniff.starts_with(&[0xFE, 0xFF]) {
            return Ok(Scan::NotUtf8);
        }
        if sniff.contains(&0) {
            return Ok(Scan::Binary);
        }
        if sniff.starts_with(&[0xEF, 0xBB, 0xBF]) {
            reader.consume(3);
        }

        let mode = self.query.mode;
        let max = self.query.max_results;
        let context = if mode == Mode::Content {
            self.query.context
        } else {
            0
        };
        let mut block = Block::new(&r.display);
        let mut before: VecDeque<(u64, String)> = VecDeque::new();
        let mut buf = Vec::new();
        // Lines read, matching lines found, the last line shown, context lines still due.
        let (mut n, mut found, mut shown, mut after) = (0u64, 0usize, 0u64, 0usize);
        let mut read = 0u64;
        let outcome = loop {
            if n % CHECK_EVERY == 0 {
                check_cancel(self.cancel)?;
                if self.out_of_time() {
                    self.stop = Some(Stop::Time);
                    break Scan::Searched;
                }
            }
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break Scan::Searched,
                Ok(got) => read += got as u64,
                Err(_) => break Scan::Unreadable,
            }
            n += 1;
            if buf.contains(&0) {
                break Scan::Binary;
            }
            let Ok(text) = std::str::from_utf8(&buf) else {
                break Scan::NotUtf8;
            };
            let line = text.trim_end_matches(['\n', '\r']);
            let hit = regex.find(line).map(|m| (m.start(), m.end()));
            if mode != Mode::Content {
                if hit.is_some() {
                    if self.hits >= max {
                        self.stop = Some(Stop::Results);
                        break Scan::Searched;
                    }
                    found += 1;
                    if mode == Mode::Files {
                        break Scan::Searched;
                    }
                }
                continue;
            }
            if self.lines + found >= max {
                // All results are in: the last one's trailing context, then one more match
                // means there are more.
                if hit.is_some() {
                    self.stop = Some(Stop::Results);
                    break Scan::Searched;
                }
                if after > 0 {
                    after -= 1;
                    if !block.add(&format!("{n}- {}", clip(line, None)), self.room()) {
                        self.stop = Some(Stop::Output);
                        break Scan::Searched;
                    }
                }
                continue;
            }
            match hit {
                Some(span) => {
                    let first = before.front().map_or(n, |(m, _)| *m);
                    let mut lines = Vec::with_capacity(before.len() + 2);
                    if context > 0 && shown > 0 && first > shown + 1 {
                        lines.push("--".to_owned());
                    }
                    for (m, t) in before.drain(..) {
                        lines.push(format!("{m}- {}", clip(&t, None)));
                    }
                    lines.push(format!("{n}: {}", clip(line, Some(span))));
                    if !block.add_all(&lines, self.room()) {
                        self.stop = Some(Stop::Output);
                        break Scan::Searched;
                    }
                    found += 1;
                    shown = n;
                    after = context;
                }
                None if after > 0 => {
                    after -= 1;
                    shown = n;
                    if !block.add(&format!("{n}- {}", clip(line, None)), self.room()) {
                        self.stop = Some(Stop::Output);
                        break Scan::Searched;
                    }
                }
                None if context > 0 => {
                    before.push_back((n, line.to_owned()));
                    if before.len() > context {
                        before.pop_front();
                    }
                }
                None => {}
            }
        };
        self.bytes_left = self.bytes_left.saturating_sub(read);
        if !matches!(outcome, Scan::Searched) {
            return Ok(outcome);
        }
        self.files += 1;
        if found > 0 {
            let added = match mode {
                Mode::Content => {
                    self.commit(block);
                    true
                }
                Mode::Files => self.push_line(&r.display),
                Mode::Count => self.push_line(&format!("{}: {found}", r.display)),
            };
            if added {
                self.hits += 1;
                self.lines += found;
            }
        }
        Ok(Scan::Searched)
    }

    /// The summary line, the skipped line if any, then the results.
    fn render(&self, shown: &str) -> String {
        let mut out = self.summary(shown);
        if let Some(line) = self.skipped_line() {
            out.push('\n');
            out.push_str(&line);
        }
        if !self.body.is_empty() {
            out.push_str("\n\n");
            out.push_str(&self.body);
        }
        out
    }

    /// Why the search is incomplete, if it is. A search that had all its results and was
    /// then stopped while looking for one more reports the result limit.
    fn reason(&self) -> Option<Stop> {
        match (self.stop, self.exhausted) {
            (Some(Stop::Output), _) => Some(Stop::Output),
            (Some(_), _) | (None, true) if self.full() => Some(Stop::Results),
            (Some(stop), _) => Some(stop),
            (None, true) => Some(Stop::Entries),
            (None, false) => None,
        }
    }

    fn summary(&self, shown: &str) -> String {
        let reason = self.reason();
        let files = count(self.files, "file", "files");
        let showing = if reason.is_some() { "Showing " } else { "" };
        let mut out = if self.query.pattern.is_none() {
            match (self.hits, reason) {
                (_, _) if self.single => format!("`{shown}` matches `glob`."),
                (0, _) if self.files == 0 => format!("No files in `{shown}`."),
                (0, None) => format!("None of the {files} match `glob`."),
                (0, Some(_)) => format!("No files match `glob` among the {files} looked at."),
                (hits, None) => format!("{hits} of {files} match `glob`."),
                (hits, Some(_)) => format!(
                    "Showing {} matching `glob` (of {} looked at).",
                    count(hits, "file", "files"),
                    self.files
                ),
            }
        } else if self.hits == 0 {
            match reason {
                _ if self.single => format!("No matches in `{shown}`."),
                _ if self.files == 0 && self.query.glob.is_some() => {
                    "No text files matching `glob` were searched.".to_owned()
                }
                _ if self.files == 0 => "No text files were searched.".to_owned(),
                None => format!("No matches in {files} searched."),
                Some(_) => format!("No matches in the {files} searched."),
            }
        } else {
            let lines = count(self.lines, "matching line", "matching lines");
            match self.query.mode {
                Mode::Files if self.single => format!("`{shown}` matches."),
                Mode::Files => format!("{showing}Matches in {} of {files} searched.", self.hits),
                _ if self.single => format!("{showing}{lines}."),
                _ => format!("{showing}{lines} in {} of {files} searched.", self.hits),
            }
        };
        if let Some(reason) = reason {
            out.push(' ');
            out.push_str(&self.incomplete(reason));
        }
        out
    }

    fn incomplete(&self, reason: Stop) -> String {
        let narrow = "narrow `path` or `glob` to search the rest";
        match reason {
            Stop::Results => format!(
                "Incomplete: stopped at max_results ({}); narrow `path`, `glob` or `pattern`{} \
                 to see more.",
                self.query.max_results,
                if (self.query.max_results as u64) < MAX_RESULTS {
                    ", or raise `max_results`"
                } else {
                    ""
                }
            ),
            Stop::Output => format!(
                "Incomplete: output limit reached; narrow `path`, `glob` or `pattern`{} to see \
                 more.",
                if self.query.mode == Mode::Content && self.query.pattern.is_some() {
                    ", or use `output_mode` `files_with_matches` or `count`,"
                } else {
                    ""
                }
            ),
            Stop::Entries => format!(
                "Incomplete: stopped after reading {} folder entries; {narrow}.",
                self.limits.entries
            ),
            Stop::Bytes => format!(
                "Incomplete: stopped after reading {} of files; {narrow}.",
                size_text(self.limits.bytes)
            ),
            Stop::Time => format!(
                "Incomplete: stopped after {} s; {narrow}.",
                self.limits.time.as_secs_f32()
            ),
        }
    }

    fn skipped_line(&self) -> Option<String> {
        let s = &self.skipped;
        let part = |n: usize, what: String| (n > 0).then(|| format!("{n} {what}"));
        let files: Vec<String> = [
            part(s.binary, "binary".into()),
            part(s.not_utf8, "non-UTF-8".into()),
            part(
                s.oversized,
                format!("over {}", size_text(self.limits.file_bytes)),
            ),
            part(s.unreadable, "unreadable".into()),
        ]
        .into_iter()
        .flatten()
        .collect();
        let entries: Vec<String> = [
            part(s.hidden, "hidden".into()),
            part(s.ignored, "git-ignored".into()),
            part(
                s.links,
                if s.links == 1 { "symlink" } else { "symlinks" }.into(),
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut out = Vec::new();
        if !files.is_empty() {
            out.push(format!("Skipped files: {}.", files.join(", ")));
        }
        if !entries.is_empty() {
            out.push(format!(
                "Not searched: {}; name one in `path` to search it{}.",
                entries.join(", "),
                if s.ignored > 0 {
                    ", or set `include_ignored` for git-ignored files"
                } else {
                    ""
                }
            ));
        }
        (!out.is_empty()).then(|| out.join(" "))
    }
}

/// Whether the innermost `.gitignore` with a say about `path` excludes it (git: a deeper
/// file overrides a shallower one; within a file, the last matching pattern wins).
fn ignored(frames: &[Frame], outer: &[(PathBuf, Gitignore)], path: &Path, is_dir: bool) -> bool {
    let inner = frames
        .iter()
        .rev()
        .filter_map(|f| f.ignore.as_ref().map(|g| (&f.dir, g)));
    let outer = outer.iter().rev().map(|(d, g)| (d, g));
    for (dir, rules) in inner.chain(outer) {
        // Relative and with `/`, so matching doesn't depend on the platform's path form.
        match rules.matched(Path::new(&rel_path(dir, path)), is_dir) {
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
            Match::None => {}
        }
    }
    false
}

/// `path` under `base`, with `/` between components on every platform.
fn rel_path(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A line as shown: at most `LINE_CHARS` characters, a longer one cut to a window around
/// `hit` (a byte range; the start when `None`), with `…` on each side that was cut.
fn clip(line: &str, hit: Option<(usize, usize)>) -> Cow<'_, str> {
    if line.len() <= LINE_CHARS {
        return Cow::Borrowed(line);
    }
    let total = line.chars().count();
    if total <= LINE_CHARS {
        return Cow::Borrowed(line);
    }
    let start = match hit {
        Some((s, e)) => {
            let at = line[..s].chars().count();
            let len = line[s..e].chars().count();
            let spare = LINE_CHARS.saturating_sub(len);
            at.saturating_sub(spare / 2).min(total - LINE_CHARS)
        }
        None => 0,
    };
    let end = start + LINE_CHARS;
    let mut out = String::with_capacity(LINE_CHARS + 8);
    if start > 0 {
        out.push('…');
    }
    out.extend(line.chars().skip(start).take(LINE_CHARS));
    if end < total {
        out.push('…');
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::super::paths::tests::{tree, Tree};
    use super::*;

    fn search(t: &Tree, args: Value) -> PathResult<String> {
        run(&t.roots, &args, 40_000, &CancellationToken::new())
    }

    fn limited(t: &Tree, args: Value, limits: Limits) -> String {
        run_with(&t.roots, &args, 40_000, &CancellationToken::new(), limits).unwrap()
    }

    fn write(t: &Tree, rel: &str, body: impl AsRef<[u8]>) {
        let path = t.base.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn first_line(out: &str) -> &str {
        out.lines().next().unwrap_or_default()
    }

    #[test]
    fn finds_text_in_a_file_and_across_folders() {
        let t = tree();
        write(
            &t,
            "ws/notes.txt",
            "alpha\nThe Needle here\nbeta\nneedle again\n",
        );
        write(&t, "ws/sub/deep.txt", "no\nneedle\n");
        write(&t, "ro/r.txt", "a needle in a granted folder\n");

        let one = search(&t, json!({ "path": "notes.txt", "pattern": "needle" })).unwrap();
        assert_eq!(
            one,
            "2 matching lines.\n\nnotes.txt\n2: The Needle here\n4: needle again"
        );
        let exact = search(
            &t,
            json!({ "path": "notes.txt", "pattern": "Needle", "case_sensitive": true }),
        )
        .unwrap();
        assert_eq!(exact, "1 matching line.\n\nnotes.txt\n2: The Needle here");

        // The workspace by default, in walk order: sorted within each folder.
        let all = search(&t, json!({ "pattern": "needle" })).unwrap();
        assert_eq!(
            all,
            "3 matching lines in 2 of 3 files searched.\n\n\
             notes.txt\n2: The Needle here\n4: needle again\n\n\
             sub/deep.txt\n2: needle"
        );
        let granted = search(&t, json!({ "path": "@ro", "pattern": "needle" })).unwrap();
        assert!(
            granted.ends_with("@ro/r.txt\n1: a needle in a granted folder"),
            "{granted}"
        );

        // Literal unless `regex`.
        write(&t, "ws/re.txt", "needle\nne+dle\n");
        let literal = search(&t, json!({ "path": "re.txt", "pattern": "ne+dle" })).unwrap();
        assert!(literal.ends_with("\n2: ne+dle"), "{literal}");
        let regex = search(
            &t,
            json!({ "path": "re.txt", "pattern": "^ne+dle$", "regex": true }),
        )
        .unwrap();
        assert!(regex.ends_with("re.txt\n1: needle"), "{regex}");
        assert_eq!(
            search(&t, json!({ "path": "re.txt", "pattern": "absent" })).unwrap(),
            "No matches in `re.txt`."
        );
    }

    #[test]
    fn modes_list_files_or_count_matching_lines() {
        let t = tree();
        write(&t, "ws/a.log", "ERROR x ERROR\nok\nERROR\n");
        write(&t, "ws/b.log", "ok\n");
        write(&t, "ws/c.log", "error\n");
        let files = search(
            &t,
            json!({ "pattern": "error", "output_mode": "files_with_matches" }),
        )
        .unwrap();
        assert_eq!(files, "Matches in 2 of 4 files searched.\n\na.log\nc.log");
        let counts = search(
            &t,
            json!({ "pattern": "ERROR", "output_mode": "count", "case_sensitive": true }),
        )
        .unwrap();
        assert_eq!(
            counts, "2 matching lines in 1 of 4 files searched.\n\na.log: 2",
            "lines, not occurrences"
        );
        let one = search(
            &t,
            json!({ "path": "a.log", "pattern": "error", "output_mode": "files_with_matches" }),
        )
        .unwrap();
        assert_eq!(one, "`a.log` matches.\n\na.log");
        assert!(
            search(&t, json!({ "pattern": "x", "output_mode": "lines" }))
                .unwrap_err()
                .contains("`content`, `files_with_matches` or `count`")
        );
    }

    #[test]
    fn a_glob_alone_lists_files_without_opening_them() {
        let t = tree();
        write(&t, "ws/main.rs", "fn main() {}\n");
        write(&t, "ws/sub/lib.RS", "binary? no\n");
        write(&t, "ws/sub/app.ts", "");
        write(&t, "ws/sub/view.tsx", "");
        write(&t, "ws/sub/deeper/x.ts", "");
        write(&t, "ws/blob.dat", [0u8, 1, 2]);

        let rs = search(&t, json!({ "glob": "*.rs" })).unwrap();
        assert_eq!(
            rs, "2 of 7 files match `glob`.\n\nmain.rs (13 B)\nsub/lib.RS (11 B)",
            "a name at any depth, in any case"
        );
        let ts = search(&t, json!({ "glob": "sub/*.{ts,tsx}" })).unwrap();
        assert!(
            ts.ends_with("\n\nsub/app.ts (0 B)\nsub/view.tsx (0 B)"),
            "a path under `path`, with braces: {ts}"
        );
        let deep = search(&t, json!({ "glob": "./sub/**/*.ts" })).unwrap();
        assert!(
            deep.ends_with("sub/app.ts (0 B)\nsub/deeper/x.ts (0 B)"),
            "{deep}"
        );
        let blob = search(&t, json!({ "glob": "**/*.DAT" })).unwrap();
        assert!(blob.ends_with("blob.dat (3 B)"), "never opened: {blob}");
        let under = search(&t, json!({ "path": "sub", "glob": "deeper/*" })).unwrap();
        assert!(under.ends_with("\n\nsub/deeper/x.ts (0 B)"), "{under}");
        assert_eq!(
            search(&t, json!({ "glob": "*.md" })).unwrap(),
            "None of the 7 files match `glob`."
        );
        // A glob narrows a text search.
        let both = search(&t, json!({ "glob": "*.rs", "pattern": "fn" })).unwrap();
        assert!(
            both.starts_with("1 matching line in 1 of 2 files searched."),
            "{both}"
        );

        let e = search(&t, json!({ "glob": "sub\\*.ts" })).unwrap_err();
        assert!(e.contains("`/`") && e.contains("sub/*.ts"), "{e}");
        assert!(search(&t, json!({ "glob": "[a" }))
            .unwrap_err()
            .contains("isn't valid"));
        let e = search(&t, json!({ "path": "main.rs", "glob": "*.ts" })).unwrap_err();
        assert!(e.contains("doesn't match `glob`"), "{e}");
        assert_eq!(
            search(&t, json!({ "path": "main.rs", "glob": "*.rs" })).unwrap(),
            "`main.rs` matches `glob`.\n\nmain.rs (13 B)"
        );
    }

    #[test]
    fn context_lines_merge_and_long_lines_are_clipped_around_the_match() {
        let t = tree();
        let body: String = (1..=20)
            .map(|i| {
                if [5, 7, 15].contains(&i) {
                    format!("hit {i}\n")
                } else {
                    format!("line {i}\n")
                }
            })
            .collect();
        write(&t, "ws/c.txt", body);
        let out = search(
            &t,
            json!({ "path": "c.txt", "pattern": "hit", "context_lines": 1 }),
        )
        .unwrap();
        assert_eq!(
            out,
            "3 matching lines.\n\nc.txt\n4- line 4\n5: hit 5\n6- line 6\n7: hit 7\n8- line 8\n\
             --\n14- line 14\n15: hit 15\n16- line 16"
        );

        let long = format!("{}NEEDLE{}\n", "a".repeat(1_500), "b".repeat(1_500));
        write(&t, "ws/min.json", format!("{long}{}\n", "c".repeat(900)));
        let out = search(
            &t,
            json!({ "path": "min.json", "pattern": "needle", "context_lines": 1 }),
        )
        .unwrap();
        let lines: Vec<&str> = out.lines().collect();
        let hit = lines[3].strip_prefix("1: ").unwrap();
        assert!(hit.starts_with('…') && hit.ends_with('…'), "{hit}");
        assert!(hit.contains("aNEEDLEb"));
        assert_eq!(hit.chars().count(), LINE_CHARS + 2);
        let after = lines[4].strip_prefix("2- ").unwrap();
        assert!(
            after.starts_with("ccc") && after.ends_with('…'),
            "the start: {after}"
        );
        // Near the end, the window keeps its full width.
        assert_eq!(
            clip(&long[..1_506], Some((1_500, 1_506))).chars().count(),
            LINE_CHARS + 1
        );
        // Multi-byte characters are cut on character boundaries.
        let wide = "é".repeat(600) + "x";
        assert!(clip(&wide, Some((1_200, 1_201))).ends_with('x'));
    }

    #[test]
    fn complete_and_incomplete_searches_read_differently() {
        let t = tree();
        for i in 0..4 {
            write(&t, &format!("ws/f{i}.txt"), "match\n");
        }
        assert_eq!(
            search(&t, json!({ "pattern": "absent" })).unwrap(),
            "No matches in 5 files searched."
        );
        // Exactly max_results: complete, even though the last file had to be read to know.
        let four = search(&t, json!({ "pattern": "match", "max_results": 4 })).unwrap();
        assert!(
            first_line(&four).starts_with("4 matching lines in 4 of 5"),
            "{four}"
        );
        assert!(!four.contains("Incomplete"));
        let three = search(&t, json!({ "pattern": "match", "max_results": 3 })).unwrap();
        assert_eq!(
            first_line(&three),
            "Showing 3 matching lines in 3 of 5 files searched. Incomplete: stopped at \
             max_results (3); narrow `path`, `glob` or `pattern`, or raise `max_results` to see more."
        );
        let listed = search(&t, json!({ "glob": "*.txt", "max_results": 2 })).unwrap();
        assert!(
            first_line(&listed).starts_with("Showing 2 files matching `glob`"),
            "{listed}"
        );
        assert!(listed.contains("max_results (2)"));

        // Every other budget, also when nothing matches.
        let tiny = |f: fn(&mut Limits)| {
            let mut l = Limits::DEFAULT;
            f(&mut l);
            l
        };
        // Which 3 entries a folder lists first is up to the file system.
        let entries = limited(&t, json!({ "pattern": "absent" }), tiny(|l| l.entries = 3));
        assert!(
            first_line(&entries).starts_with("No matches in the "),
            "{entries}"
        );
        assert!(
            first_line(&entries).ends_with(
                "Incomplete: stopped after reading 3 folder entries; narrow `path` or `glob` \
                 to search the rest."
            ),
            "{entries}"
        );
        let bytes = limited(&t, json!({ "pattern": "absent" }), tiny(|l| l.bytes = 13));
        assert!(
            bytes.contains("stopped after reading 13 B of files"),
            "{bytes}"
        );
        let time = limited(
            &t,
            json!({ "pattern": "absent" }),
            tiny(|l| l.time = Duration::ZERO),
        );
        assert!(time.contains("Incomplete: stopped after 0 s"), "{time}");
        let output = limited(&t, json!({ "pattern": "match" }), tiny(|l| l.output = 20));
        assert!(
            output.contains("Incomplete: output limit reached"),
            "{output}"
        );
    }

    #[test]
    fn output_stays_within_the_result_cap() {
        let t = tree();
        let line = format!("{}needle{}\n", "x".repeat(700), "y".repeat(700));
        for i in 0..30 {
            write(&t, &format!("ws/d/f{i:02}.txt"), line.repeat(10));
        }
        for cap in [2_000, 5_000, 40_000] {
            let out = run(
                &t.roots,
                &json!({ "pattern": "needle", "max_results": 200, "context_lines": 2 }),
                cap,
                &CancellationToken::new(),
            )
            .unwrap();
            assert!(
                out.chars().count() <= cap.min(Limits::DEFAULT.output),
                "{cap}: {}",
                out.len()
            );
            assert!(out.contains("output limit reached"), "{out}");
            assert!(out.contains("files_with_matches"));
        }
    }

    #[test]
    fn skipped_files_are_counted_and_named_ones_refused() {
        let t = tree();
        write(&t, "ws/text.txt", "\u{feff}needle with a BOM\n");
        write(&t, "ws/bin.dat", b"needle\0binary");
        write(&t, "ws/utf16.txt", [0xFF, 0xFE, b'n', 0, b'e', 0]);
        write(&t, "ws/latin1.txt", b"needle caf\xe9\n");
        write(
            &t,
            "ws/late.bin",
            [b"filler\n".repeat(2_000).as_slice(), b"needle\0\n"].concat(),
        );
        write(&t, "ws/big.txt", "needle\n".repeat(3_000));
        let mut limits = Limits::DEFAULT;
        limits.file_bytes = 15_000;
        let out = limited(&t, json!({ "pattern": "needle" }), limits);
        assert_eq!(
            out.lines().take(2).collect::<Vec<_>>(),
            [
                "1 matching line in 1 of 2 files searched.",
                "Skipped files: 2 binary, 2 non-UTF-8, 1 over 14.6 KB."
            ],
            "a NUL past the first 8 KiB still makes a file binary: {out}"
        );
        assert!(out.ends_with("text.txt\n1: needle with a BOM"), "{out}");

        for (path, what) in [
            ("bin.dat", "binary or non-UTF-8"),
            ("utf16.txt", "binary or non-UTF-8"),
            ("latin1.txt", "binary or non-UTF-8"),
        ] {
            let e = search(&t, json!({ "path": path, "pattern": "needle" })).unwrap_err();
            assert!(e.contains(what), "{path}: {e}");
        }
        let e = run_with(
            &t.roots,
            &json!({ "path": "big.txt", "pattern": "needle" }),
            40_000,
            &CancellationToken::new(),
            limits,
        )
        .unwrap_err();
        assert!(e.contains("searches files up to 14.6 KB"), "{e}");
        assert!(search(&t, json!({ "path": "nope.txt", "pattern": "x" }))
            .unwrap_err()
            .contains("doesn't exist"));
    }

    #[test]
    fn hidden_entries_and_git_folders_are_skipped_unless_named() {
        let t = tree();
        write(&t, "ws/.env", "TOKEN=needle\n");
        write(&t, "ws/.git/config", "needle\n");
        write(&t, "ws/.github/ci.yml", "needle\n");
        write(&t, "ws/seen.txt", "needle\n");
        let out = search(&t, json!({ "pattern": "needle" })).unwrap();
        assert!(!out.contains(".env") && !out.contains(".git"), "{out}");
        assert!(
            out.contains("Not searched: 3 hidden; name one in `path` to search it."),
            "{out}"
        );
        let named = search(&t, json!({ "path": ".env", "pattern": "needle" })).unwrap();
        assert!(named.ends_with(".env\n1: TOKEN=needle"), "{named}");
        let git = search(&t, json!({ "path": ".git", "pattern": "needle" })).unwrap();
        assert!(git.ends_with(".git/config\n1: needle"), "{git}");
        let listed = search(&t, json!({ "glob": "*" })).unwrap();
        assert!(!listed.contains(".env"), "{listed}");
    }

    #[test]
    fn gitignore_rules_inside_the_root_are_honoured() {
        let t = tree();
        write(&t, "rw/.gitignore", "target/\n*.log\n!keep.log\n/top.txt\n");
        write(&t, "rw/target/out.txt", "needle\n");
        write(&t, "rw/app.log", "needle\n");
        write(&t, "rw/keep.log", "needle\n");
        write(&t, "rw/top.txt", "needle\n");
        write(&t, "rw/src/top.txt", "needle\n");
        write(&t, "rw/src/.gitignore", "local.txt\n");
        write(&t, "rw/src/local.txt", "needle\n");
        write(&t, "rw/src/lib.rs", "needle\n");
        let found = |out: &str| -> Vec<String> {
            out.lines()
                .filter(|l| l.starts_with("@rw/"))
                .map(str::to_owned)
                .collect()
        };

        let out = search(&t, json!({ "path": "@rw", "pattern": "needle" })).unwrap();
        assert_eq!(
            found(&out),
            ["@rw/keep.log", "@rw/src/lib.rs", "@rw/src/top.txt"],
            "{out}"
        );
        assert!(
            out.contains("4 git-ignored") && out.contains("`include_ignored`"),
            "{out}"
        );

        // Searching a subfolder still applies the folder's root `.gitignore`.
        let sub = search(&t, json!({ "path": "@rw/src", "pattern": "needle" })).unwrap();
        assert_eq!(found(&sub), ["@rw/src/lib.rs", "@rw/src/top.txt"], "{sub}");
        let logs = search(&t, json!({ "path": "@rw", "glob": "*.log" })).unwrap();
        assert!(
            logs.contains("@rw/keep.log") && !logs.contains("app.log"),
            "{logs}"
        );

        let all = search(
            &t,
            json!({ "path": "@rw", "pattern": "needle", "include_ignored": true }),
        )
        .unwrap();
        assert_eq!(found(&all).len(), 7, "{all}");
        assert!(!all.contains("git-ignored"));
        // Named, an ignored file or folder is searched.
        let named = search(&t, json!({ "path": "@rw/app.log", "pattern": "needle" })).unwrap();
        assert!(named.starts_with("1 matching line."), "{named}");
        let inside = search(&t, json!({ "path": "@rw/target", "pattern": "needle" })).unwrap();
        assert_eq!(found(&inside), ["@rw/target/out.txt"], "{inside}");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed_and_nothing_outside_is_reached() {
        use std::os::unix::fs::symlink;
        let t = tree();
        write(&t, "out/secret.txt", "needle outside\n");
        write(&t, "ws/sub/in.txt", "needle inside\n");
        symlink(t.base.join("out"), t.base.join("ws/sub/away")).unwrap();
        symlink(t.base.join("out/secret.txt"), t.base.join("ws/file_link")).unwrap();
        symlink(t.base.join("ws/sub/in.txt"), t.base.join("ws/inner_link")).unwrap();
        let out = search(&t, json!({ "pattern": "needle" })).unwrap();
        assert!(
            !out.contains("outside") && out.contains("needle inside"),
            "{out}"
        );
        assert!(out.contains("Not searched: 3 symlinks"), "{out}");
        let listed = search(&t, json!({ "glob": "**/*" })).unwrap();
        assert!(
            !listed.contains("secret") && !listed.contains("away"),
            "{listed}"
        );
        for path in ["sub/away", "sub/away/secret.txt", "file_link"] {
            let e = search(&t, json!({ "path": path, "pattern": "needle" })).unwrap_err();
            assert!(e.contains("outside"), "{path}: {e}");
        }
        // A link that stays inside resolves when named, like read_file.
        let inner = search(&t, json!({ "path": "inner_link", "pattern": "needle" })).unwrap();
        assert!(inner.starts_with("1 matching line."), "{inner}");
    }

    #[test]
    fn arguments_are_checked_and_errors_name_no_host_path() {
        let t = tree();
        let base = t.base.display().to_string();
        let long = "x".repeat(MAX_PATTERN_CHARS + 1);
        for (args, expected) in [
            (json!({}), "give `pattern`"),
            (json!({ "pattern": "", "glob": " " }), "give `pattern`"),
            (
                json!({ "pattern": "(", "regex": true }),
                "isn't a valid regular expression",
            ),
            (json!({ "pattern": long }), "the limit is 1024"),
            (json!({ "pattern": "a\nb" }), "line break"),
            (
                json!({ "pattern": "a", "context_lines": 6 }),
                "`context_lines` must be",
            ),
            (
                json!({ "pattern": "a", "max_results": 0 }),
                "`max_results` must be",
            ),
            (
                json!({ "pattern": "a", "max_results": 201 }),
                "from 1 to 200",
            ),
            (
                json!({ "pattern": "a", "regex": "yes" }),
                "`regex` must be true or false",
            ),
            (json!({ "pattern": 3 }), "`pattern` must be a string"),
            (
                json!({ "pattern": "a", "path": "../out" }),
                "`..` is not allowed",
            ),
            (json!({ "pattern": "a", "path": "/etc" }), "absolute"),
            (json!({ "pattern": "a", "path": "~/x" }), "`~`"),
            (json!({ "pattern": "a", "path": "@nope" }), "unknown folder"),
        ] {
            let e = search(&t, args.clone()).unwrap_err();
            assert!(e.contains(expected), "{args}: {e}");
            assert!(!e.contains(&base), "{args}: {e}");
        }
        // A pattern that would compile too large is refused, not run.
        let e = search(
            &t,
            json!({ "pattern": "\\w{1000}\\w{1000}", "regex": true }),
        )
        .unwrap_err();
        assert!(e.contains("too complex"), "{e}");
        // No result names a host path either.
        write(&t, "ws/sub/x.txt", "needle\n");
        for args in [
            json!({ "pattern": "needle" }),
            json!({ "glob": "**" }),
            json!({ "pattern": "needle", "path": "@rw", "output_mode": "count" }),
        ] {
            let out = search(&t, args).unwrap();
            assert!(!out.contains(&base), "{out}");
        }
    }

    #[test]
    fn a_cancelled_search_stops() {
        let t = tree();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            run(&t.roots, &json!({ "pattern": "a" }), 40_000, &cancel).unwrap_err(),
            "cancelled"
        );
    }

    /// Cancelling from another thread stops a search in the middle of a large file.
    #[test]
    fn cancelling_stops_a_search_mid_file() {
        let t = tree();
        write(
            &t,
            "ws/huge.txt",
            "no match on this line at all\n".repeat(500_000),
        );
        let cancel = CancellationToken::new();
        let roots = t.roots.clone();
        let token = cancel.clone();
        let started = Instant::now();
        let worker = std::thread::spawn(move || {
            let mut limits = Limits::DEFAULT;
            limits.time = Duration::from_secs(60);
            run_with(
                &roots,
                &json!({ "pattern": "needle" }),
                40_000,
                &token,
                limits,
            )
        });
        std::thread::sleep(Duration::from_millis(5));
        cancel.cancel();
        let result = worker.join().unwrap();
        // A fast machine may finish first; either way it ends promptly.
        assert!(started.elapsed() < Duration::from_secs(5));
        if let Err(e) = result {
            assert_eq!(e, "cancelled");
        }
    }

    #[test]
    fn the_definition_stays_small() {
        let spec = crate::providers::ToolSpec {
            name: TOOL.name.into(),
            description: TOOL.description.into(),
            parameters: (TOOL.parameters)(),
        };
        let tokens = crate::agent::tools::definitions_tokens([&spec]);
        // About 361 today: room for a word, not for a new parameter.
        assert!(tokens <= 370, "{tokens} tokens");
    }

    /// Times searches of a real folder: `OPENGENT_TEST_SEARCH_ROOT=<folder> cargo test -p
    /// agent-core --release search_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn search_benchmark() {
        let Ok(dir) = std::env::var("OPENGENT_TEST_SEARCH_ROOT") else {
            return;
        };
        let t = tree();
        let mut roots = t.roots.clone();
        roots.folders = vec![Root {
            alias: Some("bench".into()),
            path: std::fs::canonicalize(dir).unwrap(),
            writable: false,
        }];
        for args in [
            json!({ "path": "@bench", "pattern": "RunCoordinator" }),
            json!({ "path": "@bench", "pattern": "RunCoordinator", "output_mode": "files_with_matches" }),
            json!({ "path": "@bench", "pattern": "fn", "output_mode": "count" }),
            json!({ "path": "@bench", "pattern": "zq9xj_absent" }),
            json!({ "path": "@bench", "pattern": "zq9xj_absent", "include_ignored": true }),
            json!({ "path": "@bench", "glob": "**/Cargo.toml" }),
            json!({ "path": "@bench", "pattern": "[a-z]+_[a-z]+\\(", "regex": true }),
        ] {
            let started = Instant::now();
            let out = run(&roots, &args, 40_000, &CancellationToken::new()).unwrap();
            println!(
                "{:>6} ms  {:>5} chars  {args}\n          {}",
                started.elapsed().as_millis(),
                out.chars().count(),
                out.lines().take(2).collect::<Vec<_>>().join(" | ")
            );
        }
    }
}
