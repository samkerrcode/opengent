//! Tabular data previews: a first-party CSV/TSV reader (quoted fields, embedded newlines,
//! CRLF), JSON-array and JSON Lines loaders, and per-column type inference. Kept free of
//! tool plumbing so other features (charts) can reuse it.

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

/// One cell: its text and, if known from the source (JSON), its type.
#[derive(Debug, Clone, PartialEq)]
struct Cell {
    text: String,
    kind: ColumnType,
}

impl Cell {
    fn from_text(text: String) -> Self {
        let kind = infer_text(&text);
        Self { text, kind }
    }

    fn from_json(v: &Value) -> Self {
        let (text, kind) = match v {
            Value::Null => (String::new(), ColumnType::Empty),
            Value::Bool(b) => (b.to_string(), ColumnType::Boolean),
            Value::Number(n) if n.is_i64() || n.is_u64() => (n.to_string(), ColumnType::Integer),
            Value::Number(n) => (n.to_string(), ColumnType::Number),
            Value::String(s) => (
                s.clone(),
                if is_date(s) {
                    ColumnType::Date
                } else if s.is_empty() {
                    ColumnType::Empty
                } else {
                    ColumnType::Text
                },
            ),
            other => (other.to_string(), ColumnType::Json),
        };
        Self { text, kind }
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

/// Parses delimiter-separated text into records (RFC 4180 quoting: `"` around a field,
/// `""` for a quote inside one; newlines may appear in quoted fields; CRLF or LF rows).
/// Returns the records and whether a quoted field was left open at the end.
pub fn parse_delimited(text: &str, delim: char) -> (Vec<Vec<String>>, bool) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut at_start = true;
    let mut chars = text.chars().peekable();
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
                record.push(std::mem::take(&mut field));
                at_start = true;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
                at_start = true;
            }
            c => {
                field.push(c);
                at_start = false;
            }
        }
    }
    if !field.is_empty() || !record.is_empty() || quoted {
        record.push(field);
        records.push(record);
    }
    // Blank lines are not rows.
    records.retain(|r| !(r.len() == 1 && r[0].is_empty()));
    (records, quoted)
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

fn build(format: Format, names: Vec<String>, rows: Vec<Vec<Cell>>, notes: Vec<String>) -> Preview {
    let width = names.len();
    let mut kinds = vec![ColumnType::Empty; width];
    for row in &rows {
        for (k, cell) in kinds.iter_mut().zip(row) {
            *k = k.unify(cell.kind);
        }
    }
    let shown = width.min(MAX_COLUMNS);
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
            .take(shown)
            .map(|(name, kind)| Column {
                name: cut(&name),
                kind,
            })
            .collect(),
        more_columns: width - shown,
        row_count: rows.len(),
        rows: rows
            .iter()
            .take(PREVIEW_ROWS)
            .map(|r| r.iter().take(shown).map(|c| cut(&c.text)).collect())
            .collect(),
        notes,
    }
}

fn delimited(text: &str, delim: char) -> Preview {
    let (mut records, open) = parse_delimited(text, delim);
    let mut notes = Vec::new();
    if open {
        notes.push("the file ends inside a quoted field".into());
    }
    if records.is_empty() {
        return build(Format::Delimited(delim), Vec::new(), Vec::new(), notes);
    }
    let header = records.remove(0);
    let width = header.len();
    let ragged = records.iter().filter(|r| r.len() != width).count();
    if ragged > 0 {
        notes.push(format!(
            "{ragged} row(s) have a different number of fields than the header ({width})"
        ));
    }
    let rows = records
        .into_iter()
        .map(|mut r| {
            r.resize(width, String::new());
            r.into_iter().map(Cell::from_text).collect()
        })
        .collect();
    build(Format::Delimited(delim), header, rows, notes)
}

/// Records (objects or scalars) as a table: object keys in first-seen order, or one
/// `value` column for non-objects.
fn records(format: Format, items: Vec<Value>, notes: Vec<String>) -> Preview {
    let mut names: Vec<String> = Vec::new();
    let mut scalar = false;
    for item in &items {
        match item {
            Value::Object(map) => {
                for k in map.keys() {
                    if !names.iter().any(|n| n == k) {
                        names.push(k.clone());
                    }
                }
            }
            _ => scalar = true,
        }
    }
    if scalar {
        names.push("value".into());
    }
    let rows = items
        .iter()
        .map(|item| {
            names
                .iter()
                .map(|n| match item {
                    Value::Object(map) => Cell::from_json(map.get(n).unwrap_or(&Value::Null)),
                    other if n == "value" => Cell::from_json(other),
                    _ => Cell::from_json(&Value::Null),
                })
                .collect()
        })
        .collect();
    build(format, names, rows, notes)
}

/// Previews `text` in `format`. Errors describe why the data couldn't be read.
pub fn preview(text: &str, format: Format) -> Result<Preview, String> {
    match format {
        Format::Delimited(d) => Ok(delimited(text, d)),
        Format::JsonArray => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => Ok(records(format, items, Vec::new())),
            Ok(_) => Err("the JSON is not an array of records".into()),
            Err(e) => Err(format!("the JSON can't be parsed: {e}")),
        },
        Format::JsonLines => {
            let mut items = Vec::new();
            let mut bad = 0usize;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                match serde_json::from_str::<Value>(line) {
                    Ok(v) => items.push(v),
                    Err(_) => bad += 1,
                }
            }
            let notes = if bad > 0 {
                vec![format!("{bad} line(s) are not valid JSON and were skipped")]
            } else {
                Vec::new()
            };
            Ok(records(format, items, notes))
        }
    }
}

impl Preview {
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
}
