//! `chart.v1`: the validated chart spec `create_chart` stores and the app renders as SVG.
//! Everything the model sends is checked against this small schema; nothing it authors is
//! rendered as markup.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ts_rs::TS;

/// Version of the stored chart spec. Bump it (and teach the renderer) on any breaking change.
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
pub const MAX_TITLE_CHARS: usize = 120;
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
    pub y: f64,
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

/// Fields of a `create_chart` call other than its data.
pub(crate) struct ChartHead {
    pub chart_type: ChartType,
    pub title: String,
    pub x_label: Option<String>,
    pub y_label: Option<String>,
    pub unit: Option<String>,
}

fn text_field(args: &Map<String, Value>, key: &str, max: usize) -> Result<Option<String>, String> {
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
            parsed.push(ChartPoint { x, y });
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
    if series.iter().all(|s| s.points.is_empty()) {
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
            if slices.iter().any(|p| p.y < 0.0) {
                return Err("pie chart values can't be negative".into());
            }
            if slices.iter().map(|p| p.y).sum::<f64>() <= 0.0 {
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

fn number(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// What the model learns about the chart it made: counts and ranges, never the data.
pub fn summary(spec: &ChartSpec) -> String {
    let points: usize = spec.series.iter().map(|s| s.points.len()).sum();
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
        let ys = series.points.iter().map(|p| p.y);
        let (min, max) = ys.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), y| {
            (a.min(y), b.max(y))
        });
        if series.points.is_empty() {
            s.push_str(&format!("\n- {}: no values", series.name));
        } else {
            s.push_str(&format!(
                "\n- {}: {} point(s), min {}{unit}, max {}{unit}",
                series.name,
                series.points.len(),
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
}
