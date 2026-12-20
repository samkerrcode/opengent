//! `search_files`: lines of text in files, or files by name, in the chat workspace or a
//! granted folder. Read-only. The named `path` goes through `Roots::resolve`; everything
//! under a folder is found by this module's own walk, which never follows symlinks or
//! reparse points, skips hidden entries (`.git` included) and, unless asked, what
//! `.gitignore` files inside the workspace or folder exclude, and opens each file through
//! `open_read`'s re-checks. Matching is line by line on the linear-time `regex-automata` engine,
//! a long line a window at a time so that time and cancellation are checked within it.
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
use regex_automata::meta::Regex;
use regex_automata::util::syntax;
use regex_automata::Input;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::files::{check_cancel, size_text, ToolDef, MAX_READ_BYTES};
use super::paths::{display_of, is_git_name, open_read, Access, PathResult, Resolved, Root, Roots};
use crate::domain::ToolAccess;

pub(crate) const SEARCH_FILES: &str = "search_files";

/// Results (matching lines in `content`, files otherwise) when `max_results` isn't given.
const DEFAULT_RESULTS: u64 = 50;
const MAX_RESULTS: u64 = 200;
const MAX_CONTEXT_LINES: u64 = 5;
/// Matching lines shown per file when a folder is searched in `content` mode; the rest are
/// counted. Without it, a long document or two fill `max_results` and hide every other file.
const PER_FILE: usize = 10;
/// Characters shown of one line; a longer one is clipped around its match.
const LINE_CHARS: usize = 500;
/// Longest `pattern` or `glob`, in characters.
const MAX_PATTERN_CHARS: usize = 1_024;
/// Compiled size of a pattern (its NFA and one-pass DFA), and of its lazy DFA's cache.
const REGEX_SIZE: usize = 2 * 1024 * 1024;
/// Bytes at the start of a file checked for a NUL (binary).
const SNIFF_BYTES: usize = 8 * 1024;
/// A `.gitignore` larger than this isn't read: its rules don't apply. Real ones are a few KB.
const MAX_IGNORE_FILE_BYTES: u64 = 64 * 1024;
/// Lines, or bytes, between cancellation and time checks while a file is scanned.
const CHECK_EVERY: u64 = 256;
const CHECK_BYTES: u64 = 1024 * 1024;
/// Files listed whose contents couldn't be searched but whose names match `pattern`.
const NAMES_SHOWN: usize = 20;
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
    /// Bytes of a line one search looks at: a longer line is searched in windows this long,
    /// with time and cancellation checked between them. A match costs at most linear time,
    /// but some patterns cost far more per byte than others (a lazy DFA that keeps
    /// rebuilding), up to seconds for a 16 MB line.
    pub window: usize,
    /// How far consecutive windows overlap: a match longer than this that crosses a
    /// window's end can be missed. Less than `window`.
    pub overlap: usize,
}

impl Limits {
    pub const DEFAULT: Self = Self {
        output: 8_000,
        file_bytes: MAX_READ_BYTES,
        bytes: 64 * 1024 * 1024,
        entries: 25_000,
        time: Duration::from_secs(5),
        window: 1024 * 1024,
        overlap: 64 * 1024,
    };
}

pub(crate) const TOOL: ToolDef = ToolDef {
    name: SEARCH_FILES,
    title: "Search files",
    description: "Find text in files (`pattern`), or files of any type by name (`glob`), across \
        the workspace and granted folders. Skips hidden and git-ignored files unless named in \
        `path`.",
    access: ToolAccess::ReadOnly,
    parameters: || {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Text to find: literal unless `regex`, any case unless `case_sensitive`." },
                "glob": { "type": "string", "description": "Only these files: a name (`*report*`, `*.{mp4,mov}`) or, with `/`, a path under `path` (`src/**/*.rs`). Alone, lists them." },
                "path": { "type": "string", "description": "Limit to a file or folder: `.` = workspace only, `@folder` = one granted folder. Omit for all." },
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
    if query.path.trim().is_empty() && !roots.folders.is_empty() {
        return everywhere(roots, &query, result_cap, cancel, limits);
    }
    let r = roots.resolve(&query.path, Access::Read)?;
    let meta = std::fs::metadata(&r.path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("`{}` doesn't exist", r.display),
        _ => format!("`{}` can't be read", r.display),
    })?;
    let mut search = Search::new(&query, r.root, limits, result_cap, cancel);
    // Where a search that finds nothing can look next, unless it already covered everything.
    search.wider = match (roots.folders.is_empty(), r.display == ".") {
        (true, true) => None,
        (true, false) => Some("the whole workspace"),
        (false, _) => Some("the workspace and every granted folder"),
    };
    if meta.is_dir() {
        search.walk(&r)?;
    } else if meta.is_file() {
        search.one_file(&r, &meta)?;
    } else {
        return Err(format!("`{}` is not a file or folder", r.display));
    }
    Ok(search.render(&r.display))
}

/// With `path` left out: the workspace, then each granted folder in turn, under one set of
/// limits. Models told about a granted folder take "no `path`" for "everywhere I can read"
/// and repeat empty searches of the workspace otherwise. A folder that can't be read (gone
/// since it was granted) is counted as unreadable, not an error.
fn everywhere(
    roots: &Roots,
    query: &Query,
    result_cap: usize,
    cancel: &CancellationToken,
    limits: Limits,
) -> PathResult<String> {
    let mut search = Search::new(query, &roots.workspace, limits, result_cap, cancel);
    let folders = roots.folders.iter().filter_map(|f| f.alias.as_ref());
    let starts: Vec<String> = std::iter::once(String::new())
        .chain(folders.map(|a| format!("@{a}")))
        .collect();
    for (i, start) in starts.iter().enumerate() {
        if search.stop.is_some() || search.exhausted {
            // A limit stopped it: say where, and which folders it never reached.
            search.unreached = Some((starts[i - 1].clone(), starts[i..].to_vec()));
            break;
        }
        let Ok(r) = roots.resolve(start, Access::Read) else {
            search.skipped.unreadable += 1;
            continue;
        };
        search.root = r.root;
        // A folder that can't be listed is already counted by `open_dir`.
        if let Err(e) = search.walk(&r) {
            if cancel.is_cancelled() {
                return Err(e);
            }
        }
    }
    Ok(search.render(""))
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
    /// `pattern` is a regular expression (a literal one can't be long enough to be missed
    /// across windows).
    regex: bool,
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
        // A `/` anywhere, a leading `./` or `/` too, makes it a path under `path`: `./*.rs`
        // is the files at the top, `*.rs` those at any depth.
        let by_path = text.contains('/');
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
        Ok(Self { matcher, by_path })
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
        regex,
        glob: glob.map(NameGlob::new).transpose()?,
        path: string_arg(args, "path")?.unwrap_or("").to_owned(),
        mode,
        context,
        max_results,
        include_ignored: bool_arg(args, "include_ignored")?,
    })
}

/// A literal pattern goes through `regex_syntax::escape` into the same engine (which has
/// literal fast paths), so there is one code path. Size limits bound what a model's pattern
/// costs to build and hold; `Limits::window` bounds what one search of it costs.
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
        Cow::Owned(regex_syntax::escape(pattern))
    };
    Regex::builder()
        .syntax(syntax::Config::new().case_insensitive(!case_sensitive))
        .configure(
            Regex::config()
                .nfa_size_limit(Some(REGEX_SIZE))
                .onepass_size_limit(Some(REGEX_SIZE))
                .dfa_size_limit(Some(REGEX_SIZE))
                .hybrid_cache_capacity(REGEX_SIZE),
        )
        .build(&source)
        .map_err(|e| match e.syntax_error() {
            Some(e) => format!(
                "`pattern` isn't a valid regular expression: {e}\nSet `regex` to false to \
                 search for the text as written."
            ),
            None if e.size_limit().is_some() => {
                "`pattern` is too complex to search with; use fewer or smaller repetitions".into()
            }
            None => format!("`pattern` can't be searched with: {e}"),
        })
}

/// What looking for a match in one line came to.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// A match, as a byte range of the line.
    Hit(usize, usize),
    None,
    /// `more` said to stop before the whole line was searched.
    Stopped,
}

/// A match of `re` in `line`, searching at most `window` bytes at a time and asking `more`
/// before each window of a longer line. The windows overlap by `overlap` bytes, and each one
/// sees the rest of the line for look-around (`^`, `$`, `\b`), so whatever a window finds is
/// a match of the whole line; a match longer than `overlap` that crosses a window's end can
/// be missed. It may not be the line's leftmost match: only whether, and roughly where.
fn find(
    re: &Regex,
    line: &str,
    window: usize,
    overlap: usize,
    mut more: impl FnMut() -> PathResult<bool>,
) -> PathResult<Found> {
    let hit = |m: regex_automata::Match| Found::Hit(m.start(), m.end());
    if line.len() <= window {
        return Ok(re.search(&Input::new(line)).map_or(Found::None, hit));
    }
    // A char boundary at or before `at` (one is at most 3 bytes back).
    let floor = |mut at: usize| {
        while !line.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let mut start = 0;
    loop {
        if !more()? {
            return Ok(Found::Stopped);
        }
        let end = floor((start + window).min(line.len()));
        if let Some(m) = re.search(&Input::new(line).span(start..end)) {
            return Ok(hit(m));
        }
        if end == line.len() {
            return Ok(Found::None);
        }
        // Always forward, if need be without overlap (a window barely longer than it).
        let next = floor(end - overlap.min(end));
        start = if next > start { next } else { end };
    }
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
    /// Windows: cloud files not on this computer (opening one would download it).
    online_only: usize,
    hidden: usize,
    ignored: usize,
    links: usize,
}

impl Skipped {
    /// Files reached but not searched as text.
    fn unsearchable(&self) -> usize {
        self.binary + self.not_utf8 + self.oversized + self.unreadable + self.online_only
    }
}

/// Granted folders named as not searched; the rest are counted.
const UNREACHED_NAMED: usize = 3;

/// Where a search of everything stopped and the folders it never reached, with how to
/// search one of them: an incomplete result that doesn't say so reads as "not there".
fn unreached(at: &str, left: &[String]) -> String {
    let named: Vec<String> = left
        .iter()
        .take(UNREACHED_NAMED)
        .map(|f| format!("`{f}`"))
        .collect();
    let more = left.len() - named.len();
    format!(
        "It stopped in {}; not searched: {}{}. Set `path` to one to search it.",
        if at.is_empty() {
            "the workspace".to_owned()
        } else {
            format!("`{at}`")
        },
        named.join(", "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    )
}

/// How a summary names the folder searched: the workspace's root as such, and everything
/// (`""`, `path` left out with folders granted) as such.
fn place(shown: &str) -> String {
    match shown {
        "." => "the workspace".to_owned(),
        "" => "the workspace or granted folders".to_owned(),
        _ => format!("`{shown}`"),
    }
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
    /// Matching lines counted but not shown: past `PER_FILE` in their file.
    more: usize,
    /// What leaving out `path` would search, when that is more than this search covered.
    wider: Option<&'static str>,
    /// The search named one file rather than a folder.
    single: bool,
    stop: Option<Stop>,
    /// A folder's entries weren't all read: the entry budget ran out.
    exhausted: bool,
    /// A match was found that didn't fit in the output.
    dropped: bool,
    /// `path` left out and a limit stopped the search: the root it stopped in (`""` for the
    /// workspace) and the granted folders it never reached.
    unreached: Option<(String, Vec<String>)>,
    /// A line was long enough to be searched in windows.
    windowed: bool,
    /// Files whose contents couldn't be searched (binary, not UTF-8, too large, online
    /// only) but whose names match `pattern`: how many, and the first few with their sizes.
    /// A model looking for "riverfront videos" searches for the text first.
    named: usize,
    names: Vec<(String, u64)>,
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
            more: 0,
            wider: None,
            single: false,
            stop: None,
            exhausted: false,
            dropped: false,
            unreached: None,
            windowed: false,
            named: 0,
            names: Vec::new(),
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
    fn one_file(&mut self, r: &Resolved<'_>, meta: &std::fs::Metadata) -> PathResult<()> {
        self.single = true;
        let len = meta.len();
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
        if online_only(meta) {
            // Reading it would download it; listing it (above) doesn't.
            return Err(format!(
                "`{}` is kept online only (a OneDrive or other cloud file); make it available \
                 on this computer to search it",
                r.display
            ));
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
                if let Some(rules) = self.load_ignore(&dir)? {
                    outer.push((dir.clone(), rules));
                }
                if self.stop.is_some() {
                    return Ok(());
                }
                dir.push(part);
            }
        }
        let Some(first) = self.open_dir(&start.path)? else {
            if self.stop.is_some() || self.exhausted {
                return Ok(());
            }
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
            if is_link(&meta) {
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
            if self.query.pattern.is_none() {
                // Listed from the entry, not opened: make sure it is this folder's.
                match listed_len(&entry, &path) {
                    Some(len) => self.list(&display_of(self.root, &path), len),
                    None => self.skipped.unreadable += 1,
                }
                continue;
            }
            if online_only(&meta) {
                self.skipped.online_only += 1;
                self.not_text(&path, display_of(self.root, &path), meta.len());
                continue;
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
        for (i, entry) in read.enumerate() {
            check_cancel(self.cancel)?;
            if (i as u64).is_multiple_of(CHECK_EVERY) && self.out_of_time() {
                self.stop = Some(Stop::Time);
                return Ok(None);
            }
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
        // What was listed must still be this folder, reached through no link: one swapped
        // for a link after it was checked would have listed somewhere else. (`dir` is built
        // from the canonical root and entry names, so it is its own canonical form.) Files'
        // contents are re-checked by `open_read`, listed files by `listed_len`.
        if !std::fs::canonicalize(dir).is_ok_and(|c| c == dir && c.starts_with(&self.root.path)) {
            self.skipped.unreadable += 1;
            return Ok(None);
        }
        entries.sort_by_cached_key(|e| e.file_name());
        let ignore = if self.query.include_ignored {
            None
        } else {
            self.load_ignore(dir)?
        };
        Ok(Some(Frame {
            dir: dir.to_path_buf(),
            entries: entries.into_iter(),
            ignore,
        }))
    }

    /// The rules of `dir/.gitignore`, read through the same checks as any file in the root
    /// and counted in the bytes read. Case is ignored, as git does by default on macOS and
    /// Windows.
    ///
    /// A `.gitignore` over `MAX_IGNORE_FILE_BYTES` is left out, as documented; one within it
    /// is read whole or the search stops (`Stop::Bytes`, `Stop::Time`): its rules never go
    /// missing because earlier files used the budget.
    fn load_ignore(&mut self, dir: &Path) -> PathResult<Option<Gitignore>> {
        check_cancel(self.cancel)?;
        if self.out_of_time() {
            self.stop = Some(Stop::Time);
            return Ok(None);
        }
        let path = dir.join(".gitignore");
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return Ok(None);
        };
        if !meta.is_file()
            || is_link(&meta)
            || online_only(&meta)
            || meta.len() > MAX_IGNORE_FILE_BYTES
        {
            return Ok(None);
        }
        let cap = MAX_IGNORE_FILE_BYTES.min(self.bytes_left);
        if meta.len() > cap {
            self.stop = Some(Stop::Bytes);
            return Ok(None);
        }
        let r = Resolved {
            root: self.root,
            path,
            display: String::new(),
        };
        let Ok(file) = open_read(&r) else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        let read = file.take(cap + 1).read_to_end(&mut bytes);
        self.bytes_left = self.bytes_left.saturating_sub(bytes.len() as u64);
        if read.is_err() {
            return Ok(None);
        }
        if bytes.len() as u64 > cap {
            // It grew after the check: over the size cap it is left out, over the budget the
            // search stops.
            if cap < MAX_IGNORE_FILE_BYTES {
                self.stop = Some(Stop::Bytes);
            }
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut rules = GitignoreBuilder::new(dir);
        if rules.case_insensitive(true).is_err() {
            return Ok(None);
        }
        for line in text.trim_start_matches('\u{feff}').lines() {
            // Git skips a pattern it can't read; so does this.
            let _ = rules.add_line(None, line);
        }
        Ok(rules.build().ok().filter(|r| !r.is_empty()))
    }

    /// A file the walk reached (past the glob) to search.
    fn file(&mut self, path: &Path, len: u64) -> PathResult<()> {
        let display = display_of(self.root, path);
        if len > self.limits.file_bytes {
            self.skipped.oversized += 1;
            self.not_text(path, display, len);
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
            Scan::Searched => return Ok(()),
            Scan::Binary => self.skipped.binary += 1,
            Scan::NotUtf8 => self.skipped.not_utf8 += 1,
            Scan::TooLarge => self.skipped.oversized += 1,
            Scan::Unreadable => {
                self.skipped.unreadable += 1;
                return Ok(());
            }
        }
        self.not_text(path, r.display, len);
        Ok(())
    }

    /// A file whose contents can't be searched: noted if its name matches `pattern`.
    fn not_text(&mut self, path: &Path, display: String, len: u64) {
        let Some(regex) = self.query.pattern.as_ref() else {
            return;
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if regex.is_match(name.as_ref()) {
            self.named += 1;
            if self.names.len() < NAMES_SHOWN {
                self.names.push((display, len));
            }
        }
    }

    /// Searches one file line by line, never holding more than one line (and the context
    /// before it). Results are added only once the file is known to be text.
    fn scan(&mut self, r: &Resolved<'_>) -> PathResult<Scan> {
        let query = self.query;
        let Some(regex) = query.pattern.as_ref() else {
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
        let outcome = self.scan_lines(r, regex, &mut reader);
        // Everything taken from the file, buffered or not and however the scan ended: the
        // `take` above is what reads it, so what it has left says what was read.
        let taken = len - reader.get_ref().limit();
        self.bytes_left = self.bytes_left.saturating_sub(taken);
        outcome
    }

    /// `scan` from the first byte: sniffing, then line by line.
    fn scan_lines(
        &mut self,
        r: &Resolved<'_>,
        regex: &Regex,
        reader: &mut BufReader<std::io::Take<std::fs::File>>,
    ) -> PathResult<Scan> {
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
        // Matching lines shown of this file, and those past that counted instead.
        let per_file = if self.single { usize::MAX } else { PER_FILE };
        let mut extra = 0usize;
        // Bytes read, and where the last time check was.
        let (mut read, mut checked) = (0u64, 0u64);
        // The time limit stopped the search inside this file.
        let mut cut = false;
        let (cancel, started, time) = (self.cancel, self.started, self.limits.time);
        let more = || check_cancel(cancel).map(|()| started.elapsed() < time);
        let outcome = loop {
            // From the second line: the walk checked just before it opened the file.
            if n > 0 && (n % CHECK_EVERY == 0 || read - checked >= CHECK_BYTES) {
                checked = read;
                if !more()? {
                    self.stop = Some(Stop::Time);
                    cut = true;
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
            self.windowed |= line.len() > self.limits.window;
            let hit = match find(regex, line, self.limits.window, self.limits.overlap, more)? {
                Found::Hit(start, end) => Some((start, end)),
                Found::None => None,
                Found::Stopped => {
                    self.stop = Some(Stop::Time);
                    cut = true;
                    break Scan::Searched;
                }
            };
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
            let capped = found >= per_file;
            if capped || self.lines + found >= max {
                // All results (of this file) are in: the last one's trailing context, then one
                // more match is counted in this file, or means there are more.
                if hit.is_some() {
                    if capped {
                        extra += 1;
                        continue;
                    }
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
                    let separated = lines.first().is_some_and(|l| l == "--");
                    lines.push(format!("{n}: {}", clip(line, Some(span))));
                    // Without its context if that's what doesn't fit: a match shown beats none.
                    let hit_line = &lines[lines.len() - 1];
                    let alone: &[&str] = if separated {
                        &["--", hit_line]
                    } else {
                        &[hit_line]
                    };
                    let room = self.room();
                    if !block.add_all(&lines, room) && !block.add_all(alone, room) {
                        self.stop = Some(Stop::Output);
                        self.dropped = true;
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
        if !matches!(outcome, Scan::Searched) {
            return Ok(outcome);
        }
        if cut && found == 0 {
            // Stopped before anything was found: not a file searched.
            return Ok(Scan::Searched);
        }
        self.files += 1;
        if found > 0 {
            let added = match mode {
                Mode::Content => {
                    if extra > 0 {
                        let note = format!(
                            "…and {}{extra} more in this file: name it in `path` to see them.",
                            if cut { "at least " } else { "" }
                        );
                        if !block.add(&note, self.room()) {
                            self.stop = Some(Stop::Output);
                        }
                    }
                    self.commit(block);
                    true
                }
                Mode::Files => self.push_line(&r.display),
                // A count the time limit cut short says so.
                Mode::Count if cut => self.push_line(&format!(
                    "{}: at least {found} (stopped in this file)",
                    r.display
                )),
                Mode::Count => self.push_line(&format!("{}: {found}", r.display)),
            };
            if added {
                self.hits += 1;
                self.lines += found;
                self.more += extra;
            } else {
                self.dropped = true;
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
        if self.windowed && self.query.regex {
            out.push_str(&format!(
                "\nLines over {} were searched in overlapping sections: a match longer than {} \
                 can be missed there.",
                size_text(self.limits.window as u64),
                size_text(self.limits.overlap as u64)
            ));
        }
        if let Some(names) = self.names_block() {
            out.push_str("\n\n");
            out.push_str(&names);
        }
        if !self.body.is_empty() {
            out.push_str("\n\n");
            out.push_str(&self.body);
        }
        out
    }

    /// The files whose contents couldn't be searched but whose names match `pattern`, in
    /// what is left of the output budget.
    fn names_block(&self) -> Option<String> {
        if self.named == 0 {
            return None;
        }
        let mut out = format!(
            "{} that couldn't be searched as text (binary, too large or not UTF-8) {} `pattern` \
             in {} name:",
            count(self.named, "file", "files"),
            if self.named == 1 { "matches" } else { "match" },
            if self.named == 1 { "its" } else { "their" },
        );
        let room = self.budget.saturating_sub(self.body_chars + 2);
        let mut shown = 0;
        for (display, len) in &self.names {
            let line = format!("\n{display} ({})", size_text(*len));
            let n = line.chars().count();
            if n > room.saturating_sub(out.chars().count()) {
                break;
            }
            out.push_str(&line);
            shown += 1;
        }
        if shown < self.named {
            out.push_str(&format!(
                "\n…and {} more: search with `glob` alone (`*name*`) to list files by name.",
                self.named - shown
            ));
        }
        Some(out)
    }

    /// Why the search is incomplete, if it is: the limit that stopped it. `Stop::Results`
    /// only once one more result was found, so a search that had all its results and then
    /// ran out of time looking for another says so, not "raise `max_results`".
    fn reason(&self) -> Option<Stop> {
        self.stop.or(self.exhausted.then_some(Stop::Entries))
    }

    fn summary(&self, shown: &str) -> String {
        let reason = self.reason();
        let files = count(self.files, "file", "files");
        let mut out = if self.query.pattern.is_none() {
            match (self.hits, reason) {
                (_, _) if self.single => format!("`{shown}` matches `glob`."),
                (0, _) if self.files == 0 => format!("No files in {}.", place(shown)),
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
                _ if self.dropped => {
                    "Matches were found, but even the first doesn't fit in the output.".to_owned()
                }
                _ if self.single => format!("No matches in `{shown}`."),
                _ if self.files == 0 && self.query.glob.is_some() => {
                    "No text files matching `glob` were searched.".to_owned()
                }
                _ if self.files == 0 && self.skipped.unsearchable() == 0 => {
                    format!("No files in {}.", place(shown))
                }
                _ if self.files == 0 => "No text files were searched.".to_owned(),
                None => format!("No matches in {files} searched."),
                Some(_) => format!("No matches in the {files} searched."),
            }
        } else {
            let lines = count(self.lines, "matching line", "matching lines");
            // Stopped early: the files searched so far, not all there are.
            let so_far = format!("{} searched so far", self.files);
            let mut out = match (self.query.mode, reason) {
                (Mode::Files, _) if self.single => format!("`{shown}` matches."),
                (Mode::Files, None) => format!("Matches in {} of {files} searched.", self.hits),
                (Mode::Files, Some(_)) => format!(
                    "Showing {} ({so_far}).",
                    count(self.hits, "matching file", "matching files")
                ),
                (_, None) if self.single => format!("{lines}."),
                (_, Some(_)) if self.single => format!("Showing {lines}."),
                (_, None) => format!(
                    "{} in {} of {files} searched.",
                    count(self.lines + self.more, "matching line", "matching lines"),
                    self.hits
                ),
                (_, Some(_)) => format!(
                    "Showing {lines} in {} ({so_far}).",
                    count(self.hits, "file", "files")
                ),
            };
            if self.more > 0 {
                out.push_str(&format!(" At most {PER_FILE} are shown per file."));
            }
            out
        };
        if let (0, None, Some(wider)) = (self.hits, reason, self.wider) {
            if !self.single && !self.dropped {
                out.push_str(&format!(" Leave out `path` to search {wider}."));
            }
        }
        if self.hits == 0 && self.named > 0 && !self.dropped {
            out.push_str(" Some file names match, though: see below.");
        }
        if let Some(reason) = reason {
            out.push(' ');
            out.push_str(&self.incomplete(reason));
        }
        if let Some((at, left)) = &self.unreached {
            out.push(' ');
            out.push_str(&unreached(at, left));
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
            // A glob doesn't lower the entries read: every folder is listed to find its files.
            Stop::Entries => format!(
                "Incomplete: stopped after reading {} folder entries; narrow `path` to search \
                 the rest.",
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
            part(s.online_only, "online-only".into()),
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

/// Whether the walk treats an entry as a link and doesn't follow it. On Windows that is a
/// name-surrogate reparse point (a symbolic link or junction: what std reports as a symlink);
/// other reparse points, such as OneDrive's files and folders, are walked like any other entry,
/// under the same containment checks (`open_read`, `open_dir`).
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Windows: a cloud file whose contents aren't on this computer: reading it would download it.
fn online_only(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        online_only_attributes(meta.file_attributes())
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`, `FILE_ATTRIBUTE_RECALL_ON_OPEN` or
/// `FILE_ATTRIBUTE_OFFLINE`.
#[cfg_attr(not(windows), allow(dead_code))]
fn online_only_attributes(attributes: u32) -> bool {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    attributes & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

/// The size of a file a glob-only search lists, from `path` itself and not the folder
/// listing it came from: `None` unless it is still a file there (on Unix, the same one the
/// listing named), so a folder swapped for a link while it was listed shows nothing of
/// what the link reached.
fn listed_len(entry: &DirEntry, path: &Path) -> Option<u64> {
    let now = std::fs::symlink_metadata(path).ok()?;
    if !now.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirEntryExt, MetadataExt};
        if now.ino() != entry.ino() {
            return None;
        }
    }
    #[cfg(not(unix))]
    let _ = entry;
    Some(now.len())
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

    /// The workspace unless `args` names a `path`: the fixture grants folders, which a
    /// search without `path` would cover too (`everywhere`, tested on its own).
    fn in_workspace(mut args: Value) -> Value {
        if args.get("path").is_none() {
            args["path"] = json!(".");
        }
        args
    }

    fn search(t: &Tree, args: Value) -> PathResult<String> {
        run(
            &t.roots,
            &in_workspace(args),
            40_000,
            &CancellationToken::new(),
        )
    }

    fn limited(t: &Tree, args: Value, limits: Limits) -> String {
        run_with(
            &t.roots,
            &in_workspace(args),
            40_000,
            &CancellationToken::new(),
            limits,
        )
        .unwrap()
    }

    fn write(t: &Tree, rel: &str, body: impl AsRef<[u8]>) {
        let path = t.base.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn first_line(out: &str) -> &str {
        out.lines().next().unwrap_or_default()
    }

    /// Left without `path`, a search covers the workspace and then every granted folder,
    /// under one set of limits.
    #[test]
    fn without_a_path_the_workspace_and_every_granted_folder_are_searched() {
        let t = tree();
        write(&t, "ws/notes.txt", "seatbelt in the workspace\n");
        write(
            &t,
            "ro/src/sandbox/seatbelt.rs",
            "//! The macOS backend: Seatbelt\n",
        );
        write(&t, "rw/doc.md", "nothing here\n");
        let default = |args: Value| run(&t.roots, &args, 40_000, &CancellationToken::new());
        let out = default(json!({ "pattern": "seatbelt" })).unwrap();
        assert!(
            first_line(&out).starts_with("2 matching lines in 2 of "),
            "{out}"
        );
        let ws = out.find("\nnotes.txt\n1: seatbelt").expect(&out);
        let ro = out.find("\n@ro/src/sandbox/seatbelt.rs\n1: ").expect(&out);
        assert!(ws < ro, "workspace first: {out}");
        let out = default(json!({ "glob": "*seatbelt*" })).unwrap();
        assert!(out.contains("@ro/src/sandbox/seatbelt.rs ("), "{out}");
        // `.` is the workspace alone.
        let out = default(json!({ "pattern": "seatbelt", "path": "." })).unwrap();
        assert!(!out.contains("@ro/"), "{out}");
        // Nothing anywhere: said so, as everywhere.
        let out = default(json!({ "pattern": "x", "glob": "*.none" })).unwrap();
        assert_eq!(
            first_line(&out),
            "No text files matching `glob` were searched.",
            "{out}"
        );
        // Everything was searched: no "leave out `path`".
        let out = default(json!({ "pattern": "absent" })).unwrap();
        assert!(!out.contains("Leave out"), "{out}");
        // One set of limits across all of them.
        let mut limits = Limits::DEFAULT;
        limits.time = Duration::ZERO;
        let out = run_with(
            &t.roots,
            &json!({ "pattern": "seatbelt" }),
            40_000,
            &CancellationToken::new(),
            limits,
        )
        .unwrap();
        assert!(first_line(&out).contains("stopped after 0 s"), "{out}");
        assert!(!out.contains("@ro/"), "{out}");
    }

    /// Every root is reached in order, a match in the last one alone is found, and one set
    /// of limits runs across them: a limit that stops the search says which folders it never
    /// reached, and those aren't counted as unreadable.
    #[test]
    fn a_search_of_everything_reaches_each_root_and_names_those_it_didnt() {
        let default = |t: &Tree, args: Value, limits: Limits| {
            run_with(&t.roots, &args, 40_000, &CancellationToken::new(), limits).unwrap()
        };
        let all = Limits::DEFAULT;

        let t = tree();
        write(&t, "rw/last.txt", "needle only here\n");
        let out = default(&t, json!({ "pattern": "needle" }), all);
        assert!(out.contains("@rw/last.txt\n1: needle only here"), "{out}");

        write(&t, "ws/w.txt", "needle in ws\n");
        write(&t, "ro/r2.txt", "needle in ro\n");
        let out = default(&t, json!({ "pattern": "needle" }), all);
        assert!(
            first_line(&out).starts_with("3 matching lines in 3 of "),
            "{out}"
        );
        let at = |s: &str| out.find(s).unwrap_or_else(|| panic!("{s}: {out}"));
        assert!(
            at("\nw.txt\n") < at("\n@ro/r2.txt\n") && at("\n@ro/r2.txt\n") < at("\n@rw/last.txt\n")
        );

        // Named, a folder is searched alone.
        let out = default(&t, json!({ "pattern": "needle", "path": "@ro" }), all);
        assert!(
            out.contains("@ro/r2.txt") && !out.contains("w.txt") && !out.contains("@rw/"),
            "{out}"
        );

        // One more result found in `@ro`: stopped there, `@rw` never reached.
        let out = default(&t, json!({ "pattern": "needle", "max_results": 1 }), all);
        assert!(
            first_line(&out).contains("stopped at max_results (1)"),
            "{out}"
        );
        assert!(
            first_line(&out).ends_with(
                "It stopped in `@ro`; not searched: `@rw`. Set `path` to one to search it."
            ),
            "{out}"
        );
        assert_eq!(out.matches("needle in").count(), 1, "{out}");

        // The byte budget runs across roots: the workspace's reads leave too little for
        // `@ro`'s second file.
        let t = tree();
        write(&t, "ws/w.txt", format!("needle{}\n", "w".repeat(593)));
        write(&t, "ro/r2.txt", format!("needle{}\n", "r".repeat(593)));
        let mut limits = all;
        limits.bytes = 1_000;
        let out = default(&t, json!({ "pattern": "needle" }), limits);
        assert!(first_line(&out).contains("stopped after reading"), "{out}");
        assert!(
            first_line(&out).contains("It stopped in `@ro`; not searched: `@rw`."),
            "{out}"
        );
        assert!(!out.contains("r2.txt"), "{out}");

        // The entry budget used up in the workspace: both folders named, none unreadable.
        let t = tree();
        for i in 0..5 {
            write(&t, &format!("ws/f{i}.txt"), "x\n");
        }
        let mut limits = all;
        limits.entries = 3;
        let out = default(&t, json!({ "pattern": "needle" }), limits);
        assert!(
            first_line(&out).contains("stopped after reading 3 folder entries"),
            "{out}"
        );
        assert!(
            first_line(&out).contains("It stopped in the workspace; not searched: `@ro`, `@rw`."),
            "{out}"
        );
        assert!(!out.contains("unreadable"), "{out}");

        // Complete: nothing named as not searched.
        let out = default(&t, json!({ "pattern": "needle" }), all);
        assert!(!out.contains("not searched"), "{out}");
    }

    /// More than `UNREACHED_NAMED` folders left: the rest are counted.
    #[test]
    fn unreached_folders_are_named_then_counted() {
        let left: Vec<String> = ["@a", "@b", "@c", "@d", "@e"].map(String::from).to_vec();
        assert_eq!(
            unreached("@x", &left),
            "It stopped in `@x`; not searched: `@a`, `@b`, `@c` and 2 more. Set `path` to one \
             to search it."
        );
    }

    /// An empty workspace reads as such, not as files that weren't text.
    #[test]
    fn an_empty_folder_says_it_has_no_files() {
        let t = tree();
        std::fs::create_dir_all(t.base.join("ws/empty")).unwrap();
        let wider = " Leave out `path` to search the workspace and every granted folder.";
        let out = search(&t, json!({ "pattern": "x", "path": "empty" })).unwrap();
        assert_eq!(
            first_line(&out),
            format!("No files in `empty`.{wider}"),
            "{out}"
        );
        let out = search(&t, json!({ "glob": "*.rs", "path": "empty" })).unwrap();
        assert_eq!(
            first_line(&out),
            format!("No files in `empty`.{wider}"),
            "{out}"
        );
        assert_eq!(place("."), "the workspace");
    }

    /// A text search can't read videos or other binary files, but their names are often what
    /// was meant ("find the riverfront videos"): the result lists those whose names match.
    #[test]
    fn files_that_cant_be_read_as_text_are_listed_when_their_names_match() {
        let t = tree();
        write(
            &t,
            "ws/2021-02-07/Riverfront020721.mp4",
            [b"\0\0\0 ftypmp42".as_slice(), &[0u8; 64]].concat(),
        );
        write(&t, "ws/2021-11-07/riverfront-11-7-21.MP4", [0u8; 32]);
        write(&t, "ws/2021-11-07/GOPR0078.MP4", [0u8; 32]);
        write(&t, "ws/notes.txt", "nothing here\n");
        let out = search(&t, json!({ "pattern": "riverfront" })).unwrap();
        assert!(
            first_line(&out).contains("Some file names match, though: see below."),
            "{out}"
        );
        assert!(
            out.contains("2 files that couldn't be searched as text"),
            "{out}"
        );
        assert!(
            out.contains("\n2021-02-07/Riverfront020721.mp4 (76 B)"),
            "{out}"
        );
        assert!(
            out.contains("\n2021-11-07/riverfront-11-7-21.MP4 (32 B)"),
            "{out}"
        );
        assert!(!out.contains("GOPR0078"), "{out}");

        // Text matches come first; matching names of unreadable files still show.
        write(&t, "ws/plan.txt", "riverfront ride\n");
        let out = search(&t, json!({ "pattern": "riverfront" })).unwrap();
        assert!(!first_line(&out).contains("see below"), "{out}");
        assert!(out.contains("plan.txt\n1: riverfront ride"), "{out}");
        assert!(out.contains("Riverfront020721.mp4"), "{out}");

        // A glob alone already lists them, any type, without opening them.
        let out = search(&t, json!({ "glob": "*riverfront*" })).unwrap();
        assert!(
            first_line(&out).starts_with("2 of 6 files match `glob`."),
            "{out}"
        );

        // More than fit: a count and how to list them all.
        for i in 0..30 {
            write(&t, &format!("ws/many/riverfront{i:02}.mp4"), [0u8; 8]);
        }
        let out = search(&t, json!({ "pattern": "riverfront", "path": "many" })).unwrap();
        assert!(
            out.contains("30 files that couldn't be searched as text"),
            "{out}"
        );
        assert!(
            out.contains("…and 10 more: search with `glob` alone"),
            "{out}"
        );
    }

    /// Bytes are charged as read from the file, buffered or not: files rejected while
    /// sniffed, and files left after their first match, use the budget too.
    #[test]
    fn the_byte_budget_counts_everything_read() {
        let t = tree();
        for i in 0..10 {
            write(
                &t,
                &format!("ws/bin/{i}.dat"),
                [b"\0".as_slice(), &[b'x'; 10_239]].concat(),
            );
            write(
                &t,
                &format!("ws/u16/{i}.txt"),
                [[0xFF, 0xFE].as_slice(), &[b'x'; 10_238]].concat(),
            );
            write(
                &t,
                &format!("ws/hit/{i}.txt"),
                format!("needle\n{}\n", "x".repeat(10_232)),
            );
        }
        let mut limits = Limits::DEFAULT;
        limits.bytes = 50 * 1024;
        for (path, mode) in [
            ("bin", "content"),
            ("u16", "content"),
            ("hit", "files_with_matches"),
        ] {
            let out = limited(
                &t,
                json!({ "pattern": "needle", "path": path, "output_mode": mode }),
                limits,
            );
            assert!(
                first_line(&out).contains("stopped after reading 50.0 KB"),
                "{path}: {out}"
            );
        }
        let out = limited(
            &t,
            json!({ "pattern": "needle", "path": "hit", "output_mode": "files_with_matches" }),
            limits,
        );
        assert_eq!(
            out.lines().filter(|l| l.ends_with(".txt")).count(),
            5,
            "{out}"
        );
    }

    /// A `.gitignore` within the size cap that the remaining budget can't cover stops the
    /// search: its rules aren't dropped while the files they exclude are searched.
    #[test]
    fn an_exhausted_budget_stops_before_dropping_gitignore_rules() {
        let t = tree();
        write(&t, "ws/a.txt", format!("needle{}\n", "a".repeat(993)));
        write(&t, "ws/b/.gitignore", "secret.txt\n");
        write(&t, "ws/b/secret.txt", "needle");
        let mut limits = Limits::DEFAULT;
        limits.bytes = 1_000 + 8;
        let out = limited(&t, json!({ "pattern": "needle" }), limits);
        assert!(!out.contains("secret.txt"), "{out}");
        assert!(first_line(&out).contains("stopped after reading"), "{out}");
        limits.bytes = 1_000 + 11 + 6;
        let out = limited(&t, json!({ "pattern": "needle" }), limits);
        assert!(!out.contains("secret.txt\n1:"), "{out}");
        assert!(out.contains("1 git-ignored"), "{out}");
    }

    #[test]
    fn regex_results_say_when_long_lines_were_searched_in_sections() {
        let t = tree();
        write(&t, "ws/long.txt", format!("{}needle\n", "a".repeat(5_000)));
        let mut limits = Limits::DEFAULT;
        limits.window = 1024;
        limits.overlap = 64;
        let note = "searched in overlapping sections: a match longer than 64 B can be missed";
        let out = limited(&t, json!({ "pattern": "ne+dle", "regex": true }), limits);
        assert!(out.contains(note), "{out}");
        assert!(out.contains("1: …"), "{out}");
        let out = limited(&t, json!({ "pattern": "needle" }), limits);
        assert!(!out.contains("overlapping sections"), "literal: {out}");
        let out = limited(
            &t,
            json!({ "pattern": "ne+dle", "regex": true }),
            Limits::DEFAULT,
        );
        assert!(!out.contains("overlapping sections"), "short lines: {out}");
    }

    /// Windows: a file kept online only isn't opened (that would download it), whether the
    /// walk reaches it or `path` names it; listing it by name doesn't open it.
    #[cfg(windows)]
    #[test]
    fn online_only_files_are_not_opened() {
        use std::os::windows::fs::MetadataExt;
        let t = tree();
        write(&t, "ws/cloud.txt", "needle\n");
        let path = t.base.join("ws/cloud.txt");
        let set = std::process::Command::new("attrib")
            .arg("+O")
            .arg(&path)
            .status();
        let offline = std::fs::metadata(&path).unwrap().file_attributes() & 0x1000 != 0;
        if !set.is_ok_and(|s| s.success()) || !offline {
            eprintln!("skipped: attrib +O didn't mark the file offline here");
            return;
        }
        let out = search(&t, json!({ "pattern": "needle" })).unwrap();
        assert!(
            out.contains("1 online-only") && !out.contains("cloud.txt\n1:"),
            "{out}"
        );
        let err = search(&t, json!({ "pattern": "needle", "path": "cloud.txt" })).unwrap_err();
        assert!(err.contains("kept online only"), "{err}");
        let out = search(&t, json!({ "glob": "cloud.txt" })).unwrap();
        assert!(out.contains("cloud.txt (7 B)"), "{out}");
        let _ = std::process::Command::new("attrib")
            .arg("-O")
            .arg(&path)
            .status();
    }

    /// Windows' search of a long line finds what a whole-line search does, sees the line's
    /// real ends and word boundaries at a window's edge, and stops when told to.
    #[test]
    fn long_lines_are_searched_in_windows_that_see_the_whole_line() {
        let re = |p: &str| compile(p, true, true).unwrap();
        let go = || Ok(true);
        let line = format!("{}needle{}", "a ".repeat(500), " b".repeat(500));
        let at = line.find("needle").unwrap();
        // Windows of 64 bytes overlapping by 16: the match is found wherever it falls.
        for (window, overlap) in [(64, 16), (100, 30), (7, 6), (5000, 100)] {
            assert_eq!(
                find(&re("needle"), &line, window, overlap, go).unwrap(),
                Found::Hit(at, at + 6),
                "{window}/{overlap}"
            );
            assert_eq!(
                find(&re("absent"), &line, window, overlap, go).unwrap(),
                Found::None
            );
            // `$` and `\b` at a window's end are the line's, not the window's.
            assert_eq!(
                find(&re("a$"), &line, window, overlap, go).unwrap(),
                Found::None
            );
            assert_eq!(
                find(&re(r"b$"), &line, window, overlap, go).unwrap(),
                Found::Hit(line.len() - 1, line.len())
            );
            assert_eq!(
                find(&re(r"nee\b"), &line, window, overlap, go).unwrap(),
                Found::None
            );
        }
        // Multi-byte characters across window edges.
        let wide = format!("{}ü needle", "éü".repeat(300));
        let at = wide.find("needle").unwrap();
        assert_eq!(
            find(&re("needle"), &wide, 33, 9, go).unwrap(),
            Found::Hit(at, at + 6)
        );
        // Asked before each window of a long line, never for a short one.
        let mut asked = 0;
        let stop = || {
            asked += 1;
            Ok(asked < 3)
        };
        assert_eq!(
            find(&re("absent"), &line, 64, 16, stop).unwrap(),
            Found::Stopped
        );
        assert_eq!(asked, 3);
        let never = || -> PathResult<bool> { panic!("a short line needs no check") };
        assert_eq!(
            find(&re("needle"), "needle", 64, 16, never).unwrap(),
            Found::Hit(0, 6)
        );
    }

    /// A pattern that is slow on every byte, against one multi-megabyte line: the time limit
    /// still holds, because the line is searched a window at a time. (Whether the limit is
    /// asked between windows is `long_lines_are_searched_in_windows_that_see_the_whole_line`;
    /// a faster engine may finish here first, which is fine.)
    #[test]
    fn time_limit_holds_inside_one_long_line() {
        let t = tree();
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let line: String = (0..4 << 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (b'a' + (x % 4) as u8) as char
            })
            .collect();
        write(&t, "ws/min.js", format!("{line}\n"));
        let mut limits = Limits::DEFAULT;
        limits.time = Duration::from_millis(200);
        limits.window = 32 * 1024;
        limits.overlap = 1024;
        let started = Instant::now();
        let out = limited(
            &t,
            json!({ "pattern": r"\w*a\w{20}\s", "regex": true, "path": "min.js" }),
            limits,
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        let first = first_line(&out);
        assert!(
            first.contains("stopped after 0.2 s") || first == "No matches in `min.js`.",
            "{out}"
        );
        assert!(out.contains("searched in overlapping sections"), "{out}");
    }

    #[test]
    fn a_count_cut_short_says_so_and_a_match_that_doesnt_fit_isnt_reported_as_none() {
        let t = tree();
        // A match on line 1, then a line long enough to need windows, with no time left.
        write(
            &t,
            "ws/c.txt",
            format!("needle\n{}\nneedle\n", "a".repeat(10_000)),
        );
        let mut limits = Limits::DEFAULT;
        limits.time = Duration::ZERO;
        limits.window = 1024;
        limits.overlap = 64;
        let out = limited(
            &t,
            json!({ "pattern": "needle", "path": "c.txt", "output_mode": "count", "max_results": 1 }),
            limits,
        );
        assert!(
            out.contains("c.txt: at least 1 (stopped in this file)"),
            "{out}"
        );
        // Full at max_results, but time stopped it: no "raise `max_results`".
        assert!(first_line(&out).contains("stopped after 0 s"), "{out}");
        assert!(!out.contains("max_results"), "{out}");

        // Context lines that don't fit are dropped before the match is.
        let ctx = "c".repeat(120);
        write(
            &t,
            "ws/d.txt",
            format!("{ctx}\n{ctx}\n{ctx}\nneedle here\n"),
        );
        let out = run(
            &t.roots,
            &json!({ "pattern": "needle", "path": "d.txt", "context_lines": 3 }),
            0,
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(out.contains("4: needle here"), "{out}");
        assert!(!out.contains("1- "), "{out}");
        // A match line that can't fit at all: found, not "no matches".
        write(&t, "ws/e.txt", format!("needle {}\n", "z".repeat(400)));
        let out = run(
            &t.roots,
            &json!({ "pattern": "needle", "path": "e.txt" }),
            0,
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(
            first_line(&out).starts_with("Matches were found, but even the first doesn't fit"),
            "{out}"
        );
        assert!(first_line(&out).contains("output limit reached"), "{out}");
    }

    #[test]
    fn globs_starting_with_dot_slash_are_paths_and_unicode_classes_work() {
        let t = tree();
        write(&t, "ws/top.rs", "fn main() {}\n");
        write(&t, "ws/sub/deep.rs", "fn deep() {}\n");
        let out = search(&t, json!({ "glob": "./*.rs" })).unwrap();
        assert!(out.contains("top.rs") && !out.contains("deep.rs"), "{out}");
        let out = search(&t, json!({ "glob": "*.rs" })).unwrap();
        assert!(out.contains("top.rs") && out.contains("deep.rs"), "{out}");
        write(&t, "ws/greek.txt", "αβγ\nabc\n");
        let out = search(
            &t,
            json!({ "pattern": r"\p{Greek}+", "regex": true, "path": "greek.txt" }),
        )
        .unwrap();
        assert!(out.contains("1: αβγ") && !out.contains("2: abc"), "{out}");
    }

    #[test]
    fn an_oversized_gitignore_is_not_read() {
        let t = tree();
        write(&t, "ws/hit.txt", "needle\n");
        let pad = "# padding\n".repeat(7_000);
        write(&t, "ws/.gitignore", format!("hit.txt\n{pad}"));
        let out = search(&t, json!({ "pattern": "needle" })).unwrap();
        assert!(out.contains("hit.txt"), "{out}");
        write(&t, "ws/.gitignore", "hit.txt\n");
        let out = search(&t, json!({ "pattern": "needle" })).unwrap();
        assert!(!out.contains("hit.txt\n1:"), "{out}");
    }

    #[test]
    fn online_only_files_are_told_by_their_attributes() {
        assert!(online_only_attributes(0x40_0000 | 0x400));
        assert!(online_only_attributes(0x4_0000));
        assert!(online_only_attributes(0x1000));
        // A OneDrive file that is on this computer: a reparse point, but searched.
        assert!(!online_only_attributes(0x400 | 0x20));
    }

    /// A listed file must be the one the folder listing named.
    #[cfg(unix)]
    #[test]
    fn a_listed_file_is_checked_against_its_path() {
        let t = tree();
        write(&t, "ws/a.txt", "a");
        write(&t, "ws/b.txt", "bbbb");
        let dir = t.base.join("ws");
        let entry = std::fs::read_dir(&dir)
            .unwrap()
            .map(Result::unwrap)
            .find(|e| e.file_name() == "a.txt")
            .unwrap();
        let path = dir.join("a.txt");
        assert_eq!(listed_len(&entry, &path), Some(1));
        std::fs::rename(dir.join("b.txt"), &path).unwrap();
        assert_eq!(
            listed_len(&entry, &path),
            None,
            "another file under its name"
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(listed_len(&entry, &path), None);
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
            first_line(&search(&t, json!({ "glob": "*.md" })).unwrap()),
            "None of the 7 files match `glob`. Leave out `path` to search the workspace and every \
             granted folder."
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

    /// A long document can't fill `max_results` on its own and hide every other file: a
    /// folder search shows `PER_FILE` lines a file and counts the rest; a named file shows all.
    #[test]
    fn a_folder_search_shows_a_few_lines_of_each_file() {
        let t = tree();
        let doc = format!(
            "{}other\n{}",
            "match\n".repeat(PER_FILE),
            "match\n".repeat(7)
        );
        write(&t, "ws/a.md", &doc);
        write(&t, "ws/b.rs", "match\n");
        let out = search(&t, json!({ "pattern": "match", "context_lines": 1 })).unwrap();
        assert_eq!(
            first_line(&out),
            format!(
                "{} matching lines in 2 of 3 files searched. At most {PER_FILE} are shown per file.",
                PER_FILE + 8
            ),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "{PER_FILE}: match\n{}- other\n…and 7 more in this file: name it in `path` to see them.",
                PER_FILE + 1
            )),
            "trailing context, then the count: {out}"
        );
        assert!(out.contains("b.rs\n1: match"), "{out}");
        // Results count the lines shown: two files still fit in 11.
        let out = search(&t, json!({ "pattern": "match", "max_results": 11 })).unwrap();
        assert!(!out.contains("Incomplete"), "{out}");
        let one = search(&t, json!({ "pattern": "match", "path": "a.md" })).unwrap();
        assert_eq!(
            first_line(&one),
            format!("{} matching lines.", PER_FILE + 7)
        );
        assert!(!one.contains("more in this file"), "{one}");
    }

    #[test]
    fn complete_and_incomplete_searches_read_differently() {
        let t = tree();
        for i in 0..4 {
            write(&t, &format!("ws/f{i}.txt"), "match\n");
        }
        assert_eq!(
            first_line(&search(&t, json!({ "pattern": "absent" })).unwrap()),
            "No matches in 5 files searched. Leave out `path` to search the workspace and every \
             granted folder."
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
            "Showing 3 matching lines in 3 files (5 searched so far). Incomplete: stopped at \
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
                "Incomplete: stopped after reading 3 folder entries; narrow `path` to search \
                 the rest."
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
