//! `chart.v1`: the validated chart spec `show_chart` stores and the app renders as SVG.
//! Everything the model sends is checked against this small schema; nothing it authors is
//! rendered as markup.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ts_rs::TS;

/// Version of the stored chart spec. Bump it (and teach the renderer) on any breaking change.
/// Version 1 includes `y: null` points (missing values, drawn as breaks in lines and areas).
pub const CHART_VERSION: u32 = 1;
/// Series one chart may have.
pub const MAX_SERIES: usize = 12;
/// Points per series given inline.
pub const MAX_INLINE_POINTS: usize = 200;
/// Data rows a `data_file` may have.
pub const MAX_FILE_ROWS: usize = 5_000;
/// Categories a bar chart may have (more can't be read).
pub const MAX_BAR_POINTS: usize = 200;
/// Slices a pie chart may have.
pub const MAX_PIE_SLICES: usize = 50;
pub use super::MAX_TITLE_CHARS;
pub const MAX_LABEL_CHARS: usize = 60;
/// Characters of one text x value (a category).
pub const MAX_CATEGORY_CHARS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ChartType {
    Line,
    Bar,
    Area,
    Scatter,
    Pie,
}

impl ChartType {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "line" => Self::Line,
            "bar" => Self::Bar,
            "area" => Self::Area,
            "scatter" => Self::Scatter,
            "pie" => Self::Pie,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Bar => "bar",
            Self::Area => "area",
            Self::Scatter => "scatter",
            Self::Pie => "pie",
        }
    }
}

/// An x value: a number (a linear axis) or text (categories, in order of appearance).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(untagged)]
#[ts(export)]
pub enum ChartX {
    Number(f64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ChartPoint {
    pub x: ChartX,
    /// `None`: the file row has this `x` but no value in the series (line and area charts
    /// only; the line breaks there). Inline points always have a value.
    pub y: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ChartSeries {
    pub name: String,
    pub points: Vec<ChartPoint>,
}

/// Where the chart's values came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum ChartSource {
    /// Given by the model in the call.
    Inline,
    /// Snapshotted from a workspace or granted-folder file when the chart was created;
    /// `path` is as the model named it.
    File { path: String, rows: u32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ChartSpec {
    #[serde(rename = "type")]
    pub chart_type: ChartType,
    pub title: String,
    pub x_label: Option<String>,
    pub y_label: Option<String>,
    /// Unit of the y values (`USD`, `%`, `ms`).
    pub unit: Option<String>,
    pub series: Vec<ChartSeries>,
    pub source: ChartSource,
}

impl ChartSeries {
    /// The values the series has (missing ones skipped).
    pub fn values(&self) -> impl Iterator<Item = f64> + '_ {
        self.points.iter().filter_map(|p| p.y)
    }
}

/// Fields of a `show_chart` call other than its data.
pub(crate) struct ChartHead {
    pub chart_type: ChartType,
    pub title: String,
    pub x_label: Option<String>,
    pub y_label: Option<String>,
    pub unit: Option<String>,
}

/// An optional one-line text field of at most `max` characters; empty counts as absent.
pub(super) fn text_field(
    args: &Map<String, Value>,
    key: &str,
    max: usize,
) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = clean(s);
            if s.chars().count() > max {
                return Err(format!("`{key}` is longer than {max} characters"));
            }
            Ok((!s.is_empty()).then_some(s))
        }
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

/// One line of text without control characters.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn head(args: &Map<String, Value>) -> Result<ChartHead, String> {
    let chart_type = match args.get("type") {
        Some(Value::String(s)) => ChartType::parse(s).ok_or_else(|| {
            format!("`type` must be one of line, bar, area, scatter, pie (got `{s}`)")
        })?,
        _ => return Err("`type` is required: line, bar, area, scatter or pie".into()),
    };
    let title = text_field(args, "title", MAX_TITLE_CHARS)?
        .ok_or_else(|| "`title` is required".to_owned())?;
    Ok(ChartHead {
        chart_type,
        title,
        x_label: text_field(args, "x_label", MAX_LABEL_CHARS)?,
        y_label: text_field(args, "y_label", MAX_LABEL_CHARS)?,
        unit: text_field(args, "unit", MAX_LABEL_CHARS)?,
    })
}

fn inline_x(v: &Value, at: &str) -> Result<ChartX, String> {
    match v {
        Value::Number(n) => n
            .as_f64()
            .filter(|v| v.is_finite())
            .map(ChartX::Number)
            .ok_or_else(|| format!("{at}: `x` is not a finite number")),
        Value::String(s) => {
            let s = clean(s);
            if s.is_empty() {
                return Err(format!("{at}: `x` is empty"));
            }
            Ok(ChartX::Text(s))
        }
        _ => Err(format!("{at}: `x` must be a number or a string")),
    }
}

/// The inline `series` of a call.
pub(crate) fn inline_series(v: &Value) -> Result<Vec<ChartSeries>, String> {
    let list = v
        .as_array()
        .ok_or("`series` must be an array of { name, points } objects")?;
    if list.is_empty() {
        return Err("`series` is empty".into());
    }
    if list.len() > MAX_SERIES {
        return Err(format!(
            "{} series given; a chart takes at most {MAX_SERIES}",
            list.len()
        ));
    }
    let mut out = Vec::with_capacity(list.len());
    for (i, s) in list.iter().enumerate() {
        let obj = s
            .as_object()
            .ok_or_else(|| format!("series {} must be an object", i + 1))?;
        let name = text_field(obj, "name", MAX_LABEL_CHARS)
            .map_err(|e| format!("series {}: {e}", i + 1))?
            .unwrap_or_else(|| format!("Series {}", i + 1));
        let points = obj
            .get("points")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("series `{name}` needs `points`: [{{ x, y }}, …]"))?;
        if points.len() > MAX_INLINE_POINTS {
            return Err(format!(
                "series `{name}` has {} points; inline series take at most \
                 {MAX_INLINE_POINTS} (aggregate first)",
                points.len()
            ));
        }
        let mut parsed = Vec::with_capacity(points.len());
        for (j, p) in points.iter().enumerate() {
            let at = format!("series `{name}` point {}", j + 1);
            let p = p
                .as_object()
                .ok_or_else(|| format!("{at} must be an object {{ x, y }}"))?;
            let x = inline_x(p.get("x").unwrap_or(&Value::Null), &at)?;
            let y = p
                .get("y")
                .and_then(Value::as_f64)
                .filter(|y| y.is_finite())
                .ok_or_else(|| format!("{at}: `y` must be a finite number"))?;
            parsed.push(ChartPoint { x, y: Some(y) });
        }
        out.push(ChartSeries {
            name,
            points: parsed,
        });
    }
    Ok(out)
}

/// Checks the rules that depend on the chart type, for inline and file data alike.
pub(crate) fn finish(
    head: ChartHead,
    series: Vec<ChartSeries>,
    source: ChartSource,
) -> Result<ChartSpec, String> {
    let t = head.chart_type;
    let mut series = series;
    // Only lines and areas draw a missing value (as a break); other types drop it.
    if !matches!(t, ChartType::Line | ChartType::Area) {
        for s in &mut series {
            s.points.retain(|p| p.y.is_some());
        }
    }
    if series.iter().all(|s| s.values().next().is_none()) {
        return Err("the chart has no data points".into());
    }
    let numeric = series
        .iter()
        .flat_map(|s| &s.points)
        .all(|p| matches!(p.x, ChartX::Number(_)));
    let text = series
        .iter()
        .flat_map(|s| &s.points)
        .all(|p| matches!(p.x, ChartX::Text(_)));
    if !numeric && !text {
        return Err("`x` values mix numbers and text; use one kind for every point".into());
    }
    for p in series.iter().flat_map(|s| &s.points) {
        if let ChartX::Text(s) = &p.x {
            if s.chars().count() > MAX_CATEGORY_CHARS {
                return Err(format!(
                    "an `x` value is longer than {MAX_CATEGORY_CHARS} characters"
                ));
            }
        }
    }
    match t {
        ChartType::Scatter if !numeric => {
            return Err("a scatter chart needs numeric `x` values".into());
        }
        ChartType::Pie => {
            if series.len() != 1 {
                return Err("a pie chart takes exactly one series".into());
            }
            let slices = &series[0].points;
            if slices.len() > MAX_PIE_SLICES {
                return Err(format!(
                    "{} slices; a pie chart takes at most {MAX_PIE_SLICES} (group the small ones)",
                    slices.len()
                ));
            }
            if series[0].values().any(|y| y < 0.0) {
                return Err("pie chart values can't be negative".into());
            }
            if series[0].values().sum::<f64>() <= 0.0 {
                return Err("pie chart values add up to zero".into());
            }
        }
        ChartType::Bar => {
            if let Some(s) = series.iter().find(|s| s.points.len() > MAX_BAR_POINTS) {
                return Err(format!(
                    "series `{}` has {} bars; a bar chart takes at most {MAX_BAR_POINTS} \
                     (aggregate first, or use a line chart)",
                    s.name,
                    s.points.len()
                ));
            }
        }
        _ => {}
    }
    if matches!(t, ChartType::Pie | ChartType::Bar) {
        repeated_x(&series, t, &source)?;
    }
    Ok(ChartSpec {
        chart_type: t,
        title: head.title,
        x_label: head.x_label,
        y_label: head.y_label,
        unit: head.unit,
        series,
        source,
    })
}

/// Pie slices and bars take one value per category: a repeated `x` in a series would draw
/// only one of its values (pie) or stack bars on top of each other (bar). Scatter, line and
/// area charts may repeat `x`. File values aren't quoted: the model may not read the file.
fn repeated_x(series: &[ChartSeries], t: ChartType, source: &ChartSource) -> Result<(), String> {
    #[derive(PartialEq, Eq, Hash)]
    enum Key<'a> {
        Number(u64),
        Text(&'a str),
    }
    for s in series {
        let mut seen = HashMap::with_capacity(s.points.len());
        for (i, p) in s.points.iter().enumerate() {
            let key = match &p.x {
                // `+ 0.0` folds -0 into 0, which compare equal.
                ChartX::Number(n) => Key::Number((n + 0.0).to_bits()),
                ChartX::Text(t) => Key::Text(t),
            };
            let Some(first) = seen.insert(key, i) else {
                continue;
            };
            let what = match (source, &p.x) {
                (ChartSource::Inline, ChartX::Text(v)) => format!("`x` \"{v}\""),
                (ChartSource::Inline, ChartX::Number(n)) => format!("`x` {}", number(*n)),
                (ChartSource::File { .. }, _) => "an `x_column` value".to_owned(),
            };
            let at = match source {
                ChartSource::Inline => format!("points {} and {}", first + 1, i + 1),
                ChartSource::File { .. } => "more than one row".to_owned(),
            };
            return Err(format!(
                "series `{}` has {what} in {at}; a {} chart takes one value per category. \
                 Aggregate first (for example, sum per category), or use a line or scatter chart",
                s.name,
                t.as_str()
            ));
        }
    }
    Ok(())
}

/// A value as the model reads it, with the same digits the app shows (`format.ts` `full`):
/// at least 4 decimals and at least 6 significant digits, so a small or high-precision value
/// never rounds to 0 or to its neighbour; below 1e-6, scientific notation.
pub(crate) fn number(v: f64) -> String {
    let abs = v.abs();
    if abs == 0.0 {
        return "0".to_owned();
    }
    if abs < SCIENTIFIC_BELOW {
        let s = format!("{v:.5e}");
        let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
        return format!("{}e{exp}", trim_decimals(mantissa));
    }
    if v == v.trunc() && abs < 1e15 {
        return format!("{}", v as i64);
    }
    let decimals = fraction_digits(abs);
    trim_decimals(&format!("{v:.decimals$}")).to_owned()
}

/// Below this magnitude a value is written in scientific notation.
const SCIENTIFIC_BELOW: f64 = 1e-6;

/// Decimals for a value of magnitude `abs` (1e-6 ≤ abs): 4, or more for 6 significant digits.
fn fraction_digits(abs: f64) -> usize {
    let lead = abs.log10().floor() as i32;
    (5 - lead).clamp(4, 12) as usize
}

fn trim_decimals(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// What the model learns about the chart it made: counts and ranges, never the data.
pub fn summary(spec: &ChartSpec) -> String {
    let points: usize = spec.series.iter().map(|s| s.values().count()).sum();
    let mut s = format!(
        "Created a {} chart \"{}\" and showed it to the user below this tool call: {} series, \
         {} point(s).",
        spec.chart_type.as_str(),
        spec.title,
        spec.series.len(),
        points
    );
    if let ChartSource::File { path, rows } = &spec.source {
        s.push_str(&format!(
            " Data from `{path}` ({rows} rows), snapshotted: later edits to the file don't change the chart."
        ));
    }
    let unit = spec
        .unit
        .as_deref()
        .map(|u| format!(" {u}"))
        .unwrap_or_default();
    for series in &spec.series {
        let (count, min, max) = series.values().fold(
            (0usize, f64::INFINITY, f64::NEG_INFINITY),
            |(n, a, b), y| (n + 1, a.min(y), b.max(y)),
        );
        let missing = series.points.len() - count;
        let missing = if missing > 0 {
            format!(", {missing} missing (drawn as a break in the line)")
        } else {
            String::new()
        };
        if count == 0 {
            s.push_str(&format!("\n- {}: no values", series.name));
        } else {
            s.push_str(&format!(
                "\n- {}: {count} point(s){missing}, min {}{unit}, max {}{unit}",
                series.name,
                number(min),
                number(max)
            ));
        }
    }
    s.push_str("\nState the takeaway in your reply; don't describe the chart's look.");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(args: Value) -> Result<ChartSpec, String> {
        let args = args.as_object().unwrap().clone();
        let h = head(&args)?;
        let series = inline_series(args.get("series").unwrap_or(&Value::Null))?;
        finish(h, series, ChartSource::Inline)
    }

    #[test]
    fn accepts_a_line_chart_and_cleans_text() {
        let s = spec(json!({
            "type": "line", "title": " Revenue\n", "unit": "USD",
            "series": [{ "name": "2024", "points": [{ "x": 1, "y": 2.5 }, { "x": 2, "y": 3 }] }]
        }))
        .unwrap();
        assert_eq!(s.title, "Revenue");
        assert_eq!(s.series[0].points[1].x, ChartX::Number(2.0));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["type"], "line");
        assert_eq!(json["source"]["kind"], "inline");
        assert_eq!(serde_json::from_value::<ChartSpec>(json).unwrap(), s);
    }

    #[test]
    fn rejects_bad_input_with_a_reason() {
        let base = |t: &str, series: Value| json!({ "type": t, "title": "t", "series": series });
        let one = json!([{ "name": "a", "points": [{ "x": "a", "y": 1 }] }]);
        for (args, needle) in [
            (json!({ "title": "t", "series": one }), "`type` is required"),
            (
                json!({ "type": "donut", "title": "t", "series": one }),
                "must be one of",
            ),
            (
                json!({ "type": "bar", "series": one }),
                "`title` is required",
            ),
            (base("bar", json!([])), "empty"),
            (base("scatter", one.clone()), "numeric `x`"),
            (
                base(
                    "bar",
                    json!([{ "points": [{ "x": 1, "y": 1 }, { "x": "b", "y": 1 }] }]),
                ),
                "mix",
            ),
            (
                base("bar", json!([{ "points": [{ "x": 1, "y": "high" }] }])),
                "finite number",
            ),
            (
                base("pie", json!([{ "points": [{ "x": "a", "y": -1 }] }])),
                "negative",
            ),
            (
                base("pie", json!([{ "points": [{ "x": "a", "y": 0 }] }])),
                "zero",
            ),
            (base("pie", json!([one[0], one[0]])), "exactly one series"),
        ] {
            let e = spec(args.clone()).unwrap_err();
            assert!(e.contains(needle), "{args}: {e}");
        }
    }

    #[test]
    fn pie_and_bar_reject_repeated_x_but_others_allow_it() {
        let dup = json!([{ "name": "s", "points": [
            { "x": "A", "y": 2 }, { "x": "B", "y": 5 }, { "x": "A", "y": 3 }
        ] }]);
        for t in ["pie", "bar"] {
            let e = spec(json!({ "type": t, "title": "t", "series": dup })).unwrap_err();
            assert!(
                e.contains("\"A\" in points 1 and 3") && e.contains("Aggregate first"),
                "{t}: {e}"
            );
        }
        let e = spec(
            json!({ "type": "bar", "title": "t", "series": [{ "points": [
            { "x": 0, "y": 1 }, { "x": -0.0, "y": 2 }
        ] }] }),
        )
        .unwrap_err();
        assert!(e.contains("`x` 0 in points 1 and 2"), "{e}");
        // The same x in different series is a grouped bar, not a repeat.
        let grouped = json!([
            { "name": "a", "points": [{ "x": "A", "y": 1 }] },
            { "name": "b", "points": [{ "x": "A", "y": 2 }] }
        ]);
        assert!(spec(json!({ "type": "bar", "title": "t", "series": grouped })).is_ok());
        let numeric = json!([{ "points": [{ "x": 1, "y": 2 }, { "x": 1, "y": 3 }] }]);
        for t in ["scatter", "line", "area"] {
            assert!(
                spec(json!({ "type": t, "title": "t", "series": numeric })).is_ok(),
                "{t}"
            );
        }
        // File values aren't quoted back to the model.
        let h = head(json!({ "type": "pie", "title": "t" }).as_object().unwrap()).unwrap();
        let series = inline_series(&dup).unwrap();
        let e = finish(
            h,
            series,
            ChartSource::File {
                path: "d.csv".into(),
                rows: 3,
            },
        )
        .unwrap_err();
        assert!(
            e.contains("more than one row") && !e.contains("\"A\""),
            "{e}"
        );
    }

    #[test]
    fn enforces_series_and_point_limits() {
        let pts: Vec<Value> = (0..=MAX_INLINE_POINTS)
            .map(|i| json!({ "x": i, "y": 1 }))
            .collect();
        let e = spec(json!({ "type": "line", "title": "t", "series": [{ "points": pts }] }))
            .unwrap_err();
        assert!(e.contains("at most 200"), "{e}");
        let many: Vec<Value> = (0..=MAX_SERIES)
            .map(|_| json!({ "points": [{ "x": 1, "y": 1 }] }))
            .collect();
        let e = spec(json!({ "type": "line", "title": "t", "series": many })).unwrap_err();
        assert!(e.contains("at most 12"), "{e}");
    }

    #[test]
    fn summary_gives_ranges_not_data() {
        let s = spec(json!({
            "type": "bar", "title": "Sales", "unit": "%",
            "series": [{ "name": "EU", "points": [{ "x": "Q1", "y": 1.5 }, { "x": "Q2", "y": -2 }] }]
        }))
        .unwrap();
        let text = summary(&s);
        assert!(text.contains("bar chart \"Sales\""), "{text}");
        assert!(
            text.contains("EU: 2 point(s), min -2 %, max 1.5 %"),
            "{text}"
        );
        assert!(!text.contains("Q1"));
    }

    #[test]
    fn summary_numbers_keep_small_and_precise_values() {
        assert_eq!(number(0.0), "0");
        assert_eq!(number(3.0), "3");
        assert_eq!(number(-1.5), "-1.5");
        assert_eq!(number(1234567.891), "1234567.891");
        assert_eq!(number(0.00004), "0.00004");
        assert_eq!(number(0.000123456), "0.000123456");
        assert_eq!(number(1.000049), "1.00005", "6 significant digits");
        assert_eq!(number(1.00004), "1.00004");
        assert_eq!(number(2.0 / 3.0), "0.666667");
        assert_eq!(number(0.1 + 0.2), "0.3");
        assert_eq!(number(4e-8), "4e-8");
        assert_eq!(number(-1.23456789e-9), "-1.23457e-9");
        let s = spec(json!({
            "type": "line", "title": "Rate",
            "series": [{ "name": "p", "points": [{ "x": 1, "y": 0.00004 }, { "x": 2, "y": 0.00009 }] }]
        }))
        .unwrap();
        let text = summary(&s);
        assert!(text.contains("min 0.00004, max 0.00009"), "{text}");
    }

    fn gapped(t: ChartType) -> Result<ChartSpec, String> {
        let pt = |x: f64, y: Option<f64>| ChartPoint {
            x: ChartX::Number(x),
            y,
        };
        let h = ChartHead {
            chart_type: t,
            title: "t".into(),
            x_label: None,
            y_label: None,
            unit: None,
        };
        let series = vec![ChartSeries {
            name: "s".into(),
            points: vec![pt(1.0, Some(1.0)), pt(2.0, None), pt(3.0, Some(3.0))],
        }];
        finish(
            h,
            series,
            ChartSource::File {
                path: "d.csv".into(),
                rows: 3,
            },
        )
    }

    #[test]
    fn only_lines_and_areas_keep_missing_values() {
        for t in [ChartType::Line, ChartType::Area] {
            let s = gapped(t).unwrap();
            assert_eq!(s.series[0].points.len(), 3, "{t:?}");
            let json = serde_json::to_value(&s).unwrap();
            assert_eq!(json["series"][0]["points"][1]["y"], Value::Null);
            assert_eq!(serde_json::from_value::<ChartSpec>(json).unwrap(), s);
        }
        for t in [ChartType::Bar, ChartType::Scatter] {
            let s = gapped(t).unwrap();
            assert_eq!(s.series[0].points.len(), 2, "{t:?}");
        }
    }

    #[test]
    fn a_series_of_only_missing_values_is_no_data() {
        let h = head(json!({ "type": "line", "title": "t" }).as_object().unwrap()).unwrap();
        let series = vec![ChartSeries {
            name: "s".into(),
            points: vec![ChartPoint {
                x: ChartX::Number(1.0),
                y: None,
            }],
        }];
        let e = finish(h, series, ChartSource::Inline).unwrap_err();
        assert!(e.contains("no data points"), "{e}");
    }
}
