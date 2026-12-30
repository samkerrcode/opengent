//! Tabular data previews: a first-party CSV/TSV reader (quoted fields, embedded newlines,
//! CRLF), JSON-array and JSON Lines loaders, and per-column type inference. Kept free of
//! tool plumbing so other features (charts) can reuse it.
//!
//! Readers are streaming accumulators rather than table materializers: column types are
//! updated as rows pass, only the columns that can be displayed are inspected, and only the
//! five sample rows are retained. The input byte cap therefore bounds the working set too —
//! a wide ragged CSV or sparse JSON document cannot multiply into rows × columns cells.

use std::collections::{HashMap, HashSet};

use serde::de::{SeqAccess, Visitor};
use serde::Deserializer as _;
use serde_json::Value;

/// Rows included in a preview.
pub const PREVIEW_ROWS: usize = 5;
/// Characters kept per previewed cell.
pub const MAX_CELL_CHARS: usize = 200;
/// Columns described in a preview; the rest are counted.
pub const MAX_COLUMNS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Delimiter-separated text with a header row (`,` or `\t`).
    Delimited(char),
    JsonArray,
    JsonLines,
}

impl Format {
    /// Picks a format from the file extension; `None` if unsupported.
    pub fn from_name(name: &str) -> Option<Self> {
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        match ext.as_str() {
            "csv" => Some(Self::Delimited(',')),
            "tsv" | "tab" => Some(Self::Delimited('\t')),
            "json" => Some(Self::JsonArray),
            "jsonl" | "ndjson" => Some(Self::JsonLines),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Delimited('\t') => "TSV",
            Self::Delimited(_) => "CSV",
            Self::JsonArray => "JSON array",
            Self::JsonLines => "JSON Lines",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnType {
    Integer,
    Number,
    Boolean,
    Date,
    Text,
    /// Nested JSON objects or arrays.
    Json,
    /// Values of several types.
    Mixed,
    /// No non-empty values.
    Empty,
}

impl ColumnType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Date => "date",
            Self::Text => "text",
            Self::Json => "json",
            Self::Mixed => "mixed",
            Self::Empty => "empty",
        }
    }

    /// The column type covering both.
    fn unify(self, other: Self) -> Self {
        use ColumnType::*;
        match (self, other) {
            (a, b) if a == b => a,
            (Empty, x) | (x, Empty) => x,
            (Integer, Number) | (Number, Integer) => Number,
            _ => Mixed,
        }
    }
}

fn json_kind(v: &Value) -> ColumnType {
    match v {
        Value::Null => ColumnType::Empty,
        Value::Bool(_) => ColumnType::Boolean,
        Value::Number(n) if n.is_i64() || n.is_u64() => ColumnType::Integer,
        Value::Number(_) => ColumnType::Number,
        Value::String(s) => {
            if is_date(s) {
                ColumnType::Date
            } else if s.is_empty() {
                ColumnType::Empty
            } else {
                ColumnType::Text
            }
        }
        _ => ColumnType::Json,
    }
}

fn json_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    b.len() >= 10
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && (b.len() == 10 || matches!(b[10], b'T' | b' '))
}

/// Type of a value read as text (CSV).
pub fn infer_text(raw: &str) -> ColumnType {
    let s = raw.trim();
    if s.is_empty() {
        return ColumnType::Empty;
    }
    let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        return ColumnType::Integer;
    }
    if s.parse::<f64>().is_ok_and(f64::is_finite) && s.bytes().any(|b| b.is_ascii_digit()) {
        return ColumnType::Number;
    }
    if s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("false") {
        return ColumnType::Boolean;
    }
    if is_date(s) {
        return ColumnType::Date;
    }
    ColumnType::Text
}

/// Scans delimiter-separated text row by row. Only the first `keep_fields` field strings of
/// each row are retained, but `width` is the row's full field count. Returns whether a
/// quoted field was left open at the end.
fn scan_delimited(
    text: &str,
    delim: char,
    keep_fields: usize,
    mut row_out: impl FnMut(Vec<String>, usize),
) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut record = Vec::new();
    let mut width = 0usize;
    let mut field = String::new();
    let mut quoted = false;
    let mut at_start = true;
    let mut chars = text.chars().peekable();

    fn finish_field(record: &mut Vec<String>, field: &mut String, width: &mut usize, keep: usize) {
        *width += 1;
        if *width <= keep {
            record.push(std::mem::take(field));
        } else {
            field.clear();
        }
    }

    fn finish_row(
        record: &mut Vec<String>,
        width: &mut usize,
        row_out: &mut impl FnMut(Vec<String>, usize),
    ) {
        // Blank lines are not rows.
        if !(*width == 1 && record.first().is_some_and(String::is_empty)) {
            row_out(std::mem::take(record), *width);
        } else {
            record.clear();
        }
        *width = 0;
    }

    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                c => field.push(c),
            }
            continue;
        }
        match c {
            '"' if at_start => {
                quoted = true;
                at_start = false;
            }
            c if c == delim => {
                finish_field(&mut record, &mut field, &mut width, keep_fields);
                at_start = true;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                finish_field(&mut record, &mut field, &mut width, keep_fields);
                finish_row(&mut record, &mut width, &mut row_out);
                at_start = true;
            }
            c => {
                field.push(c);
                at_start = false;
            }
        }
    }
    if !field.is_empty() || !record.is_empty() || quoted || width > 0 {
        finish_field(&mut record, &mut field, &mut width, keep_fields);
        finish_row(&mut record, &mut width, &mut row_out);
    }
    quoted
}

/// Parses delimiter-separated text into records (RFC 4180 quoting: `"` around a field,
/// `""` for a quote inside one; newlines may appear in quoted fields; CRLF or LF rows).
/// Returns the records and whether a quoted field was left open at the end.
///
/// This helper materializes every row, so it is kept for tests of the scanner; `preview`
/// uses the streaming scanner directly so its working set stays bounded.
#[cfg(test)]
fn parse_delimited(text: &str, delim: char) -> (Vec<Vec<String>>, bool) {
    let mut rows = Vec::new();
    let open = scan_delimited(text, delim, usize::MAX, |row, _| rows.push(row));
    (rows, open)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub kind: ColumnType,
}

/// A summary of a table, ready to describe to a model.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub format: Format,
    pub columns: Vec<Column>,
    /// Columns beyond `MAX_COLUMNS`, not described.
    pub more_columns: usize,
    pub row_count: usize,
    /// The first `PREVIEW_ROWS` rows, cells cut at `MAX_CELL_CHARS`.
    pub rows: Vec<Vec<String>>,
    /// Data issues worth mentioning (ragged rows, unterminated quote).
    pub notes: Vec<String>,
}

fn build(
    format: Format,
    names: Vec<String>,
    kinds: Vec<ColumnType>,
    total_columns: usize,
    row_count: usize,
    rows: Vec<Vec<String>>,
    notes: Vec<String>,
) -> Preview {
    let shown = names.len();
    let cut = |s: &str| -> String {
        if s.chars().count() > MAX_CELL_CHARS {
            let mut t: String = s.chars().take(MAX_CELL_CHARS).collect();
            t.push('…');
            t
        } else {
            s.to_owned()
        }
    };
    Preview {
        format,
        columns: names
            .into_iter()
            .zip(kinds)
            .map(|(name, kind)| Column {
                name: cut(&name),
                kind,
            })
            .collect(),
        more_columns: total_columns.saturating_sub(shown),
        row_count,
        rows: rows
            .iter()
            .map(|r| r.iter().take(shown).map(|c| cut(c)).collect())
            .collect(),
        notes,
    }
}

struct DelimitedTable {
    names: Vec<String>,
    kinds: Vec<ColumnType>,
    width: usize,
    shown: usize,
    row_count: usize,
    ragged: usize,
    samples: Vec<Vec<String>>,
    seen_header: bool,
}

impl DelimitedTable {
    fn new() -> Self {
        Self {
            names: Vec::new(),
            kinds: Vec::new(),
            width: 0,
            shown: 0,
            row_count: 0,
            ragged: 0,
            samples: Vec::new(),
            seen_header: false,
        }
    }

    fn row(&mut self, row: Vec<String>, width: usize) {
        if !self.seen_header {
            self.seen_header = true;
            self.width = width;
            self.shown = width.min(MAX_COLUMNS);
            self.names = row;
            self.names.resize(self.shown, String::new());
            self.kinds = vec![ColumnType::Empty; self.shown];
            return;
        }
        self.row_count += 1;
        if width != self.width {
            self.ragged += 1;
        }
        for (i, text) in row.iter().enumerate().take(self.shown.min(width)) {
            self.kinds[i] = self.kinds[i].unify(infer_text(text));
        }
        if self.samples.len() < PREVIEW_ROWS {
            let mut sample = vec![String::new(); self.shown];
            for (i, text) in row.into_iter().enumerate().take(self.shown.min(width)) {
                sample[i] = text;
            }
            self.samples.push(sample);
        }
    }

    fn finish(self, format: Format, notes: &mut Vec<String>) -> Preview {
        if self.ragged > 0 {
            notes.push(format!(
                "{} row(s) have a different number of fields than the header ({})",
                self.ragged, self.width
            ));
        }
        if !self.seen_header {
            return build(
                format,
                Vec::new(),
                Vec::new(),
                0,
                0,
                Vec::new(),
                std::mem::take(notes),
            );
        }
        build(
            format,
            self.names,
            self.kinds,
            self.width,
            self.row_count,
            self.samples,
            std::mem::take(notes),
        )
    }
}

fn delimited(text: &str, delim: char) -> Preview {
    let mut table = DelimitedTable::new();
    let open = scan_delimited(text, delim, MAX_COLUMNS, |row, width| table.row(row, width));
    let mut notes = Vec::new();
    if open {
        notes.push("the file ends inside a quoted field".into());
    }
    table.finish(Format::Delimited(delim), &mut notes)
}

#[derive(Debug)]
struct JsonSampleRow {
    cells: Vec<String>,
    scalar: String,
}

/// Streaming accumulator for JSON records. Object keys are counted once; only the first
/// `MAX_COLUMNS` keys get type state, and sparse rows never materialize absent cells.
struct JsonTable {
    names: Vec<String>,
    positions: HashMap<String, usize>,
    seen_keys: HashSet<String>,
    kinds: Vec<ColumnType>,
    scalar_seen: bool,
    scalar_kind: ColumnType,
    row_count: usize,
    samples: Vec<JsonSampleRow>,
}

impl JsonTable {
    fn new() -> Self {
        Self {
            names: Vec::new(),
            positions: HashMap::new(),
            seen_keys: HashSet::new(),
            kinds: Vec::new(),
            scalar_seen: false,
            scalar_kind: ColumnType::Empty,
            row_count: 0,
            samples: Vec::new(),
        }
    }

    fn remember_key(&mut self, key: &str) {
        if self.seen_keys.contains(key) {
            return;
        }
        self.seen_keys.insert(key.to_owned());
        if self.names.len() < MAX_COLUMNS {
            let index = self.names.len();
            self.names.push(key.to_owned());
            self.positions.insert(key.to_owned(), index);
            self.kinds.push(ColumnType::Empty);
        }
    }

    fn push(&mut self, item: Value) {
        self.row_count += 1;
        let sample = self.samples.len() < PREVIEW_ROWS;
        match item {
            Value::Object(map) => {
                let mut cells = sample.then(|| vec![String::new(); self.names.len()]);
                for (key, value) in map {
                    self.remember_key(&key);
                    let Some(&index) = self.positions.get(&key) else {
                        continue;
                    };
                    self.kinds[index] = self.kinds[index].unify(json_kind(&value));
                    if let Some(cells) = cells.as_mut() {
                        if cells.len() <= index {
                            cells.resize(index + 1, String::new());
                        }
                        cells[index] = json_text(&value);
                    }
                }
                if let Some(cells) = cells {
                    self.samples.push(JsonSampleRow {
                        cells,
                        scalar: String::new(),
                    });
                }
            }
            other => {
                self.scalar_seen = true;
                self.scalar_kind = self.scalar_kind.unify(json_kind(&other));
                if sample {
                    self.samples.push(JsonSampleRow {
                        cells: vec![String::new(); self.names.len()],
                        scalar: json_text(&other),
                    });
                }
            }
        }
    }

    fn finish(self, format: Format, notes: Vec<String>) -> Preview {
        let object_columns = self.seen_keys.len();
        let total_columns = object_columns + usize::from(self.scalar_seen);
        let shown = total_columns.min(MAX_COLUMNS);
        let mut names = self.names;
        let mut kinds = self.kinds;
        if self.scalar_seen && names.len() < shown {
            names.push("value".into());
            kinds.push(self.scalar_kind);
        }
        let object_shown = object_columns.min(MAX_COLUMNS).min(names.len());
        let rows = self
            .samples
            .into_iter()
            .map(|mut row| {
                row.cells.resize(object_shown, String::new());
                if self.scalar_seen && names.len() == shown && shown > object_shown {
                    row.cells.push(row.scalar);
                }
                row.cells
            })
            .collect();
        build(
            format,
            names,
            kinds,
            total_columns,
            self.row_count,
            rows,
            notes,
        )
    }
}

struct ArrayVisitor {
    table: JsonTable,
}

impl<'de> Visitor<'de> for ArrayVisitor {
    type Value = JsonTable;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a JSON array")
    }

    fn visit_seq<A>(mut self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while let Some(item) = seq.next_element::<Value>()? {
            self.table.push(item);
        }
        Ok(self.table)
    }
}

fn json_array(text: &str) -> Result<Preview, String> {
    if !text.trim_start().starts_with('[') {
        return Err("the JSON is not an array of records".into());
    }
    let mut de = serde_json::Deserializer::from_str(text);
    let table = de
        .deserialize_seq(ArrayVisitor {
            table: JsonTable::new(),
        })
        .map_err(|e| format!("the JSON can't be parsed: {e}"))?;
    de.end()
        .map_err(|e| format!("the JSON can't be parsed: {e}"))?;
    Ok(table.finish(Format::JsonArray, Vec::new()))
}

fn json_lines(text: &str) -> Preview {
    let mut table = JsonTable::new();
    let mut bad = 0usize;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(v) => table.push(v),
            Err(_) => bad += 1,
        }
    }
    let notes = if bad > 0 {
        vec![format!("{bad} line(s) are not valid JSON and were skipped")]
    } else {
        Vec::new()
    };
    table.finish(Format::JsonLines, notes)
}

/// Previews `text` in `format`. Errors describe why the data couldn't be read.
pub fn preview(text: &str, format: Format) -> Result<Preview, String> {
    match format {
        Format::Delimited(d) => Ok(delimited(text, d)),
        Format::JsonArray => json_array(text),
        Format::JsonLines => Ok(json_lines(text)),
    }
}

/// Characters kept of a column name and of a cell where room is short (`render_within`).
const SHORT_CELL_CHARS: usize = 60;

impl Preview {
    /// `render`, in at most `max` characters: columns and rows that don't fit are left out,
    /// and cells are cut shorter. The rows show the columns listed.
    pub fn render_within(&self, max: usize) -> String {
        let full = self.render();
        if full.chars().count() <= max {
            return full;
        }
        let total = self.columns.len() + self.more_columns;
        let mut s = format!(
            "Format: {}\nRows: {} (not counting the header)\nColumns ({total}):",
            self.format.label(),
            self.row_count,
        );
        let notes: String = self.notes.iter().map(|n| format!("\nNote: {n}")).collect();
        let mut left = max.saturating_sub(s.chars().count() + notes.chars().count());
        let short = |s: &str| -> String {
            match s.char_indices().nth(SHORT_CELL_CHARS) {
                Some((at, _)) => format!("{}…", &s[..at]),
                None => s.to_owned(),
            }
        };
        // Half for the columns, so there is room for a row or two.
        let mut shown = 0;
        let mut for_columns = (left / 2).saturating_sub("\n- … 1000000 more columns".len());
        for c in &self.columns {
            let line = format!("\n- {} ({})", short(&c.name), c.kind.as_str());
            let len = line.chars().count();
            if len > for_columns {
                break;
            }
            for_columns -= len;
            left -= len;
            s.push_str(&line);
            shown += 1;
        }
        if shown < total {
            let line = format!("\n- … {} more columns", total - shown);
            left = left.saturating_sub(line.chars().count());
            s.push_str(&line);
        }
        let mut rows = String::new();
        let mut count = 0;
        const ROWS: &str = "\nFirst 5 row(s), one JSON array per row, of the columns listed:";
        left = left.saturating_sub(ROWS.len());
        for r in self.rows.iter().filter(|_| shown > 0) {
            let cells: Vec<String> = r.iter().take(shown).map(|c| short(c)).collect();
            let line = format!("\n{}", serde_json::to_string(&cells).unwrap_or_default());
            let len = line.chars().count();
            if len > left {
                break;
            }
            left -= len;
            rows.push_str(&line);
            count += 1;
        }
        if count > 0 {
            s.push_str(&ROWS.replacen('5', &count.to_string(), 1));
            s.push_str(&rows);
        }
        s + &notes
    }

    /// Plain-text description for the model: format, columns with types, row count, and
    /// the first rows as JSON arrays (unambiguous for any cell content).
    pub fn render(&self) -> String {
        let mut s = format!(
            "Format: {}\nRows: {} (not counting the header)\nColumns ({}):",
            self.format.label(),
            self.row_count,
            self.columns.len() + self.more_columns
        );
        for c in &self.columns {
            s.push_str(&format!("\n- {} ({})", c.name, c.kind.as_str()));
        }
        if self.more_columns > 0 {
            s.push_str(&format!("\n- … {} more columns", self.more_columns));
        }
        if !self.rows.is_empty() {
            s.push_str(&format!(
                "\nFirst {} row(s), one JSON array per row in column order:",
                self.rows.len()
            ));
            for r in &self.rows {
                s.push('\n');
                s.push_str(&serde_json::to_string(r).unwrap_or_default());
            }
        }
        for n in &self.notes {
            s.push_str(&format!("\nNote: {n}"));
        }
        s
    }
}

/// An x value read for a chart: a number, or text (a category, a date).
#[derive(Debug, Clone, PartialEq)]
pub enum XCell {
    Number(f64),
    Text(String),
}

/// The chart columns of a table: one x value and one y per requested column for each row
/// (`None` = empty or missing cell, a gap in that series).
#[derive(Debug, Clone, PartialEq)]
pub struct ChartColumns {
    pub rows: Vec<(XCell, Vec<Option<f64>>)>,
}

/// Why `read_columns` couldn't read a table.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnsError {
    /// More data rows than allowed; `rows` counts them all.
    TooManyRows {
        rows: usize,
        limit: usize,
    },
    Invalid(String),
}

impl std::fmt::Display for ColumnsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyRows { rows, limit } => {
                write!(f, "the data has {rows} rows; the limit is {limit}")
            }
            Self::Invalid(e) => f.write_str(e),
        }
    }
}

fn number_cell(raw: &str) -> Option<f64> {
    matches!(infer_text(raw), ColumnType::Integer | ColumnType::Number)
        .then(|| raw.trim().parse::<f64>().ok())
        .flatten()
        .filter(|v| v.is_finite())
}

fn y_text(raw: &str, column: &str, row: usize) -> Result<Option<f64>, ColumnsError> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    // The error names the cell, never its value: it goes to the model, which may not be
    // allowed to read the file.
    number_cell(raw).map(Some).ok_or_else(|| {
        let what = match infer_text(raw) {
            ColumnType::Integer | ColumnType::Number => "a number out of range",
            ColumnType::Boolean => "a boolean",
            ColumnType::Date => "a date",
            _ => "text",
        };
        ColumnsError::Invalid(format!("row {row}: `{column}` holds {what}, not a number"))
    })
}

fn y_json(v: Option<&Value>, column: &str, row: usize) -> Result<Option<f64>, ColumnsError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64().filter(|v| v.is_finite())),
        Some(Value::String(s)) => y_text(s, column, row),
        Some(other) => Err(ColumnsError::Invalid(format!(
            "row {row}: `{column}` is {}, not a number",
            json_kind(other).as_str()
        ))),
    }
}

fn x_json(v: Option<&Value>) -> Option<XCell> {
    match v? {
        Value::Null => None,
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()).map(XCell::Number),
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => Some(XCell::Text(s.trim().to_owned())),
        other => Some(XCell::Text(json_text(other))),
    }
}

fn x_text(raw: &str) -> Option<XCell> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    Some(number_cell(s).map_or_else(|| XCell::Text(s.to_owned()), XCell::Number))
}

/// Collects rows up to `limit`, counting the rest for the error.
struct RowSink {
    rows: Vec<(XCell, Vec<Option<f64>>)>,
    count: usize,
    limit: usize,
}

impl RowSink {
    fn push(&mut self, x: Option<XCell>, ys: Vec<Option<f64>>) {
        self.count += 1;
        if self.count > self.limit {
            return;
        }
        // A row without an x value can't be placed on the chart.
        if let Some(x) = x {
            self.rows.push((x, ys));
        }
    }

    fn finish(self) -> Result<ChartColumns, ColumnsError> {
        if self.count > self.limit {
            return Err(ColumnsError::TooManyRows {
                rows: self.count,
                limit: self.limit,
            });
        }
        Ok(ChartColumns { rows: self.rows })
    }
}

fn missing_column(name: &str, available: &[String]) -> ColumnsError {
    let mut shown: Vec<&str> = available.iter().take(20).map(String::as_str).collect();
    if available.len() > shown.len() {
        shown.push("…");
    }
    ColumnsError::Invalid(format!(
        "there is no column `{name}`; the columns are: {}",
        shown.join(", ")
    ))
}

/// Reads the `x` column and the `ys` columns of every row of a table, for a chart. Values
/// must be numbers in the y columns (empty cells are gaps). At most `limit` data rows.
pub fn read_columns(
    text: &str,
    format: Format,
    x: &str,
    ys: &[&str],
    limit: usize,
) -> Result<ChartColumns, ColumnsError> {
    let mut sink = RowSink {
        rows: Vec::new(),
        count: 0,
        limit,
    };
    match format {
        Format::Delimited(delim) => {
            let mut header: Option<Vec<String>> = None;
            let mut index: Vec<usize> = Vec::new();
            let mut failed: Option<ColumnsError> = None;
            // Like `preview_data`, only the first `MAX_COLUMNS` fields of a row are kept, so
            // a very wide file (or one of nothing but delimiters) can't balloon in memory.
            let open = scan_delimited(text, delim, MAX_COLUMNS, |row, width| {
                if failed.is_some() {
                    return;
                }
                if header.is_none() {
                    let names: Vec<String> = row.iter().map(|c| c.trim().to_owned()).collect();
                    for want in std::iter::once(&x).chain(ys) {
                        match names.iter().position(|n| n == want) {
                            Some(i) => index.push(i),
                            None if width > MAX_COLUMNS => {
                                failed = Some(ColumnsError::Invalid(format!(
                                    "there is no column `{want}` in the first {MAX_COLUMNS} of \
                                     {width} columns, which is all a chart reads; write the \
                                     columns you need to a smaller file first"
                                )));
                                return;
                            }
                            None => {
                                failed = Some(missing_column(want, &names));
                                return;
                            }
                        }
                    }
                    header = Some(names);
                    return;
                }
                let cell = |i: usize| row.get(i).map_or("", String::as_str);
                let line = sink.count + 1;
                if sink.count >= limit {
                    sink.push(None, Vec::new());
                    return;
                }
                let mut values = Vec::with_capacity(ys.len());
                for (k, col) in ys.iter().enumerate() {
                    match y_text(cell(index[k + 1]), col, line) {
                        Ok(v) => values.push(v),
                        Err(e) => {
                            failed = Some(e);
                            return;
                        }
                    }
                }
                sink.push(x_text(cell(index[0])), values);
            });
            if let Some(e) = failed {
                return Err(e);
            }
            if header.is_none() {
                return Err(ColumnsError::Invalid("the file is empty".into()));
            }
            if open {
                return Err(ColumnsError::Invalid(
                    "the file ends inside a quoted field".into(),
                ));
            }
        }
        Format::JsonArray | Format::JsonLines => {
            let mut keys: HashSet<String> = HashSet::new();
            let mut record = |item: Value, sink: &mut RowSink| -> Result<(), ColumnsError> {
                let line = sink.count + 1;
                if sink.count >= limit {
                    sink.push(None, Vec::new());
                    return Ok(());
                }
                let Value::Object(map) = item else {
                    return Err(ColumnsError::Invalid(format!(
                        "row {line} is not an object; charts read records with named fields"
                    )));
                };
                if keys.len() < MAX_COLUMNS {
                    keys.extend(map.keys().take(MAX_COLUMNS).cloned());
                }
                let mut values = Vec::with_capacity(ys.len());
                for col in ys {
                    values.push(y_json(map.get(*col), col, line)?);
                }
                sink.push(x_json(map.get(x)), values);
                Ok(())
            };
            if format == Format::JsonArray {
                if !text.trim_start().starts_with('[') {
                    return Err(ColumnsError::Invalid(
                        "the JSON is not an array of records".into(),
                    ));
                }
                let items: Vec<Value> = serde_json::from_str(text)
                    .map_err(|e| ColumnsError::Invalid(format!("the JSON can't be parsed: {e}")))?;
                for item in items {
                    record(item, &mut sink)?;
                }
            } else {
                for (n, line) in text
                    .lines()
                    .enumerate()
                    .filter(|(_, l)| !l.trim().is_empty())
                {
                    let item = serde_json::from_str::<Value>(line).map_err(|_| {
                        ColumnsError::Invalid(format!("line {} is not valid JSON", n + 1))
                    })?;
                    record(item, &mut sink)?;
                }
            }
            // A column no record has is a mistake, not a gap.
            if sink.count > 0 {
                let mut known: Vec<String> = keys.iter().cloned().collect();
                known.sort();
                for want in std::iter::once(&x).chain(ys) {
                    if !keys.contains(*want) && keys.len() < MAX_COLUMNS {
                        return Err(missing_column(want, &known));
                    }
                }
            }
        }
    }
    sink.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_handles_quotes_embedded_newlines_and_crlf() {
        let (rows, open) = parse_delimited(
            "\u{feff}name,note\r\n\"Smith, J\",\"said \"\"hi\"\"\nthen left\"\r\nlast,\r\n\r\n",
            ',',
        );
        assert!(!open);
        assert_eq!(
            rows,
            vec![
                vec!["name", "note"],
                vec!["Smith, J", "said \"hi\"\nthen left"],
                vec!["last", ""],
            ]
        );
        let (rows, open) = parse_delimited("a\tb\n1\t\"x", '\t');
        assert!(open);
        assert_eq!(rows[1], vec!["1", "x"]);
    }

    #[test]
    fn types_are_inferred_per_column() {
        let p = preview(
            "id,price,ok,day,name,blank\n1,2.5,true,2024-01-02,a,\n-2,3,FALSE,2024-02-03T10:00:00Z,b,\n",
            Format::Delimited(','),
        )
        .unwrap();
        let kinds: Vec<_> = p.columns.iter().map(|c| c.kind).collect();
        use ColumnType::*;
        assert_eq!(kinds, vec![Integer, Number, Boolean, Date, Text, Empty]);
        assert_eq!(p.row_count, 2);
        let mixed = preview("v\n1\nx\n", Format::Delimited(',')).unwrap();
        assert_eq!(mixed.columns[0].kind, Mixed);
    }

    #[test]
    fn json_array_and_lines_become_tables() {
        let p = preview(
            r#"[{"a":1,"b":"x"},{"a":2.5,"c":[1]},{"a":null,"b":"2024-05-06"}]"#,
            Format::JsonArray,
        )
        .unwrap();
        assert_eq!(
            p.columns,
            vec![
                Column {
                    name: "a".into(),
                    kind: ColumnType::Number
                },
                Column {
                    name: "b".into(),
                    kind: ColumnType::Mixed
                },
                Column {
                    name: "c".into(),
                    kind: ColumnType::Json
                },
            ]
        );
        assert_eq!(p.rows[1], vec!["2.5", "", "[1]"]);
        assert!(preview("{}", Format::JsonArray).is_err());
        let l = preview(
            "{\"x\":true}\n\nnot json\n{\"x\":false}\n",
            Format::JsonLines,
        )
        .unwrap();
        assert_eq!(l.row_count, 2);
        assert_eq!(l.columns[0].kind, ColumnType::Boolean);
        assert!(l.notes[0].contains("1 line"));
    }

    #[test]
    fn preview_is_bounded_and_renders() {
        let mut csv = String::from("text\n");
        for i in 0..20 {
            csv.push_str(&format!("{}{i}\n", "y".repeat(300)));
        }
        let p = preview(&csv, Format::Delimited(',')).unwrap();
        assert_eq!(p.rows.len(), PREVIEW_ROWS);
        assert_eq!(p.rows[0][0].chars().count(), MAX_CELL_CHARS + 1);
        let out = p.render();
        assert!(
            out.contains("Format: CSV")
                && out.contains("Rows: 20")
                && out.contains("- text (text)")
        );
        let ragged = preview("a,b\n1\n1,2,3\n", Format::Delimited(',')).unwrap();
        assert!(ragged.notes[0].contains("2 row(s)"));
        assert_eq!(Format::from_name("x.TSV"), Some(Format::Delimited('\t')));
        assert_eq!(Format::from_name("x.txt"), None);
    }

    #[test]
    fn wide_ragged_csv_and_sparse_json_keep_bounded_sample_rows() {
        let header = (0..150)
            .map(|i| format!("c{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut csv = format!("{header}\n");
        for i in 0..30 {
            csv.push_str(if i % 2 == 0 { "1\n" } else { "1,2,3\n" });
        }
        let p = preview(&csv, Format::Delimited(',')).unwrap();
        assert_eq!(p.row_count, 30);
        assert_eq!(p.columns.len(), MAX_COLUMNS);
        assert_eq!(p.more_columns, 50);
        assert_eq!(p.rows.len(), PREVIEW_ROWS);
        assert!(p.rows.iter().all(|r| r.len() == MAX_COLUMNS));
        assert!(p.notes.iter().any(|n| n.contains("30 row(s)")));

        let mut json = String::from("[");
        for i in 0..150 {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!("{{\"k{i}\":{i}}}"));
        }
        json.push(']');
        let p = preview(&json, Format::JsonArray).unwrap();
        assert_eq!(p.row_count, 150);
        assert_eq!(p.columns.len(), MAX_COLUMNS);
        assert_eq!(p.more_columns, 50);
        assert_eq!(p.rows.len(), PREVIEW_ROWS);
        assert!(p.rows.iter().all(|r| r.len() == MAX_COLUMNS));
        assert!(p.rows.iter().flatten().filter(|c| !c.is_empty()).count() <= PREVIEW_ROWS);
    }

    #[test]
    fn read_columns_reads_quoted_csv_with_gaps() {
        let csv = "\u{feff}month,\"sales, EU\",cost\r\nJan,\"1,5\",2\r\n\"Feb\",3,\r\n,4,4\r\n2024-03,5.5,1e2\r\n";
        // `1,5` inside quotes is one field (and not a number).
        let e = read_columns(csv, Format::Delimited(','), "month", &["sales, EU"], 10).unwrap_err();
        assert!(
            e.to_string().contains("row 1") && e.to_string().contains("not a number"),
            "{e}"
        );
        let t = read_columns(csv, Format::Delimited(','), "month", &["cost"], 10).unwrap();
        assert_eq!(
            t.rows,
            vec![
                (XCell::Text("Jan".into()), vec![Some(2.0)]),
                (XCell::Text("Feb".into()), vec![None]),
                (XCell::Text("2024-03".into()), vec![Some(100.0)]),
            ],
            "the row without an x value is skipped"
        );
        let n = read_columns(
            "x\ty\n1\t2\n3\t4\n",
            Format::Delimited('\t'),
            "x",
            &["y"],
            10,
        )
        .unwrap();
        assert_eq!(n.rows[1], (XCell::Number(3.0), vec![Some(4.0)]));
    }

    #[test]
    fn read_columns_errors_never_quote_cell_values() {
        let secret = "s3cr3t-cell-value";
        let csv = format!("x,y\n1,2\n2,{secret}\n");
        let e = read_columns(&csv, Format::Delimited(','), "x", &["y"], 10).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("row 2") && e.contains("`y` holds text"), "{e}");
        assert!(!e.contains(secret), "{e}");
        let json = format!(r#"[{{"x": 1, "y": 2}}, {{"x": 2, "y": "{secret}"}}]"#);
        let e = read_columns(&json, Format::JsonArray, "x", &["y"], 10).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("row 2") && e.contains("`y` holds text"), "{e}");
        assert!(!e.contains(secret), "{e}");
        let lines = format!("{{\"x\": 1, \"y\": \"{secret}\"}}\n");
        let e = read_columns(&lines, Format::JsonLines, "x", &["y"], 10).unwrap_err();
        assert!(!e.to_string().contains(secret), "{e}");
        let e = read_columns(
            "x,y\n1,2024-01-02\n",
            Format::Delimited(','),
            "x",
            &["y"],
            10,
        )
        .unwrap_err();
        assert!(e.to_string().contains("holds a date"), "{e}");
    }

    #[test]
    fn read_columns_reads_only_the_first_columns_of_wide_files() {
        // A header of nothing but delimiters keeps at most `MAX_COLUMNS` fields per row.
        let wide = format!("x{}\n1{}\n", ",".repeat(5_000), ",".repeat(5_000));
        let e = read_columns(&wide, Format::Delimited(','), "x", &["far"], 10).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("first 100 of 5001 columns"), "{e}");
        let mut header: Vec<String> = (0..150).map(|i| format!("c{i}")).collect();
        header[0] = "x".into();
        let row: Vec<String> = (0..150).map(|i| i.to_string()).collect();
        let text = format!("{}\n{}\n", header.join(","), row.join(","));
        let t = read_columns(&text, Format::Delimited(','), "x", &["c99"], 10).unwrap();
        assert_eq!(t.rows[0], (XCell::Number(0.0), vec![Some(99.0)]));
        let e = read_columns(&text, Format::Delimited(','), "x", &["c120"], 10).unwrap_err();
        assert!(e.to_string().contains("first 100 of 150"), "{e}");
    }

    #[test]
    fn read_columns_reads_json_arrays_and_lines() {
        let arr = r#"[{"t": 1, "v": 2.5, "w": "3"}, {"t": 2, "v": null}, {"t": "x", "v": 1}]"#;
        let t = read_columns(arr, Format::JsonArray, "t", &["v", "w"], 10).unwrap();
        assert_eq!(t.rows[0], (XCell::Number(1.0), vec![Some(2.5), Some(3.0)]));
        assert_eq!(t.rows[1], (XCell::Number(2.0), vec![None, None]));
        assert_eq!(t.rows[2].0, XCell::Text("x".into()));
        let lines = "{\"a\": \"q1\", \"b\": 1}\n\n{\"a\": \"q2\", \"b\": 2}\n";
        let t = read_columns(lines, Format::JsonLines, "a", &["b"], 10).unwrap();
        assert_eq!(t.rows.len(), 2);
        let e = read_columns(
            r#"[{"a": 1, "b": true}]"#,
            Format::JsonArray,
            "a",
            &["b"],
            10,
        )
        .unwrap_err();
        assert!(e.to_string().contains("not a number"), "{e}");
        let e = read_columns("[1, 2]", Format::JsonArray, "a", &["b"], 10).unwrap_err();
        assert!(e.to_string().contains("not an object"), "{e}");
        let e = read_columns("{\"a\": 1}\nnope\n", Format::JsonLines, "a", &["a"], 10).unwrap_err();
        assert!(e.to_string().contains("line 2"), "{e}");
    }

    #[test]
    fn read_columns_names_missing_columns_and_counts_overflow() {
        let e = read_columns("a,b\n1,2\n", Format::Delimited(','), "a", &["c"], 10).unwrap_err();
        assert!(
            e.to_string().contains("no column `c`") && e.to_string().contains("a, b"),
            "{e}"
        );
        let e = read_columns(r#"[{"a": 1}]"#, Format::JsonArray, "a", &["z"], 10).unwrap_err();
        assert!(e.to_string().contains("no column `z`"), "{e}");
        let body: String = std::iter::once("x,y\n".to_owned())
            .chain((0..12).map(|i| format!("{i},{i}\n")))
            .collect();
        assert_eq!(
            read_columns(&body, Format::Delimited(','), "x", &["y"], 10).unwrap_err(),
            ColumnsError::TooManyRows {
                rows: 12,
                limit: 10
            }
        );
        assert!(matches!(
            read_columns("", Format::Delimited(','), "x", &["y"], 10),
            Err(ColumnsError::Invalid(_))
        ));
    }
}
