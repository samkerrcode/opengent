//! The artifact tools' definitions, and `show_chart`'s input: a chart from inline series or
//! a table file. `show_canvas`'s input is checked in `canvas`. The tool plumbing (policies,
//! storage, the result parts) is in `native::host`.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::canvas::MAX_HTML_BYTES;
use super::chart::{
    self, ChartPoint, ChartSeries, ChartSource, ChartSpec, ChartX, MAX_FILE_ROWS, MAX_SERIES,
};
use crate::domain::{ToolAccess, ToolPolicy};
use crate::native::files::{read_text, ToolDef, MAX_PREVIEW_BYTES};
use crate::native::paths::{Access, Roots};
use crate::native::preview::{self, ColumnsError, Format, XCell};

pub const SHOW_CHART: &str = "show_chart";
pub const SHOW_CANVAS: &str = "show_canvas";

/// Names artifact tools shipped under before, with their current names. Policies stored by
/// tool name (Settings, a chat's overrides, an agent's permissions) are read under the
/// current name, so a tool the user set to Ask or Block keeps that policy across a rename.
/// Stored chat history keeps the old names; replaying it needs no mapping.
const RENAMED: &[(&str, &str)] = &[("create_chart", SHOW_CHART)];

/// Moves policies stored under an old artifact tool name to its current name. An entry
/// already stored under the current name wins.
pub(crate) fn migrate_renamed_policies(policies: &mut BTreeMap<String, ToolPolicy>) {
    for (old, new) in RENAMED {
        if let Some(policy) = policies.remove(*old) {
            policies.entry((*new).to_owned()).or_insert(policy);
        }
    }
}

/// Renames old artifact tool names in a list of tool names, keeping it free of duplicates.
pub(crate) fn migrate_renamed_names(names: &mut Vec<String>) {
    for (old, new) in RENAMED {
        if let Some(i) = names.iter().position(|n| n == old) {
            if names.iter().any(|n| n == new) {
                names.remove(i);
            } else {
                names[i] = (*new).to_owned();
            }
        }
    }
}

pub(crate) const TOOLS: [ToolDef; 2] = [
    ToolDef {
        name: SHOW_CHART,
        title: "Show chart",
        description: "Show the user a chart (line, bar, area, scatter or pie) below this call. \
            Pass the values inline as `series`, or, when offered, name a CSV/TSV/JSON/JSON \
            Lines file with `data_file`, `x_column` and `y_columns` so the data never has to \
            pass through the conversation. Returns the row count and each series' min and max.",
        access: ToolAccess::ReadOnly,
        parameters: || parameters(false),
    },
    ToolDef {
        name: SHOW_CANVAS,
        title: "Show canvas",
        description: "Show the user an interactive HTML page (a calculator, simulation, game \
            or small widget) below this call. Pass one self-contained HTML document of at most \
            512 KB as `html`: inline scripts and styles only, images and fonts as data: URIs, \
            and any data it needs embedded. Put `<meta charset=\"utf-8\">` first in its head, \
            so its text shows correctly if the user exports the page and opens it in a \
            browser. It runs sandboxed, without network, storage or files, and only when the \
            user starts it.",
        access: ToolAccess::ReadOnly,
        parameters: canvas_parameters,
    },
];

pub(crate) fn def(name: &str) -> Option<&'static ToolDef> {
    TOOLS.iter().find(|t| t.name == name)
}

fn canvas_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string", "description": "Short canvas title." },
            "html": {
                "type": "string",
                "description": format!(
                    "The complete HTML document, at most {} KB. Nothing external: no \
                     `<script src>`, stylesheet links, web fonts or remote images.",
                    MAX_HTML_BYTES / 1024
                )
            }
        },
        "required": ["title", "html"]
    })
}

/// `show_chart`'s schema; the file fields are offered only when native tools are on for the
/// run and `preview_data` runs without asking.
pub(crate) fn parameters(file_allowed: bool) -> Value {
    let mut props = json!({
        "type": { "type": "string", "enum": ["line", "bar", "area", "scatter", "pie"] },
        "title": { "type": "string", "description": "Short chart title." },
        "x_label": { "type": "string", "description": "X axis label." },
        "y_label": { "type": "string", "description": "Y axis label." },
        "unit": { "type": "string", "description": "Unit of the y values, e.g. `USD`, `%`, `ms`." },
        "series": {
            "type": "array",
            "maxItems": MAX_SERIES,
            "description": "Inline data: at most 12 series of at most 200 points. Every `x` is a \
                number, or every `x` is a category or date string. A pie chart takes one series.",
            "items": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "points": {
                        "type": "array",
                        "maxItems": chart::MAX_INLINE_POINTS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "x": { "type": ["number", "string"] },
                                "y": { "type": "number" }
                            },
                            "required": ["x", "y"]
                        }
                    }
                },
                "required": ["name", "points"]
            }
        }
    });
    if file_allowed {
        let p = props.as_object_mut().expect("object");
        p.insert(
            "data_file".into(),
            json!({ "type": "string", "description": "Instead of `series`: a .csv, .tsv, .json \
                (array of records) or .jsonl file (relative path, or `@folder/...`), at most \
                5,000 rows and 5 MB. Call preview_data first to learn its columns." }),
        );
        p.insert(
            "x_column".into(),
            json!({ "type": "string", "description": "With `data_file`: the x column." }),
        );
        p.insert(
            "y_columns".into(),
            json!({ "type": "array", "items": { "type": "string" }, "maxItems": MAX_SERIES,
                "description": "With `data_file`: numeric columns, one series each. An empty \
                cell is a missing value: line and area charts break there." }),
        );
    }
    json!({ "type": "object", "properties": props, "required": ["type", "title"] })
}

/// Builds the chart a call describes. `roots` is `None` when native tools aren't available
/// to the run, which rules out `data_file`. `commands` says whether `run_command` is offered
/// to the run (an over-limit file error suggests aggregating with it only then). `Err` texts
/// are tool errors for the model.
pub(crate) fn build(
    args: &Value,
    roots: Option<&Roots>,
    commands: bool,
) -> Result<ChartSpec, String> {
    let args = args.as_object().ok_or("the arguments must be an object")?;
    let head = chart::head(args)?;
    let file = args.get("data_file").filter(|v| !v.is_null());
    let series = args.get("series").filter(|v| !v.is_null());
    match (series, file) {
        (Some(_), Some(_)) => Err("pass either `series` or `data_file`, not both".into()),
        (None, None) => Err("pass the data as `series` (or `data_file` for a file)".into()),
        (Some(s), None) => chart::finish(head, chart::inline_series(s)?, ChartSource::Inline),
        (None, Some(f)) => {
            let roots = roots.ok_or(
                "`data_file` needs native tools, which aren't on for this chat; pass the values \
                 as inline `series`",
            )?;
            let path = f.as_str().ok_or("`data_file` must be a path string")?;
            let (series, path, rows) = file_series(roots, path, args, commands)?;
            chart::finish(head, series, ChartSource::File { path, rows })
        }
    }
}

fn file_series(
    roots: &Roots,
    path: &str,
    args: &Map<String, Value>,
    commands: bool,
) -> Result<(Vec<ChartSeries>, String, u32), String> {
    let x = args
        .get("x_column")
        .and_then(Value::as_str)
        .ok_or("`data_file` needs `x_column`")?;
    let ys: Vec<&str> = match args.get("y_columns") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().ok_or("`y_columns` must be strings"))
            .collect::<Result<_, _>>()?,
        Some(Value::String(s)) => vec![s.as_str()],
        _ => return Err("`data_file` needs `y_columns`".into()),
    };
    if ys.is_empty() {
        return Err("`y_columns` is empty".into());
    }
    if ys.len() > MAX_SERIES {
        return Err(format!("a chart takes at most {MAX_SERIES} `y_columns`"));
    }
    if ys.iter().enumerate().any(|(i, y)| ys[..i].contains(y)) {
        return Err("`y_columns` lists a column twice".into());
    }
    let r = roots.resolve(path, Access::Read)?;
    let format = Format::from_name(&r.display).ok_or_else(|| {
        format!(
            "`{}`: charts read .csv, .tsv, .json and .jsonl files",
            r.display
        )
    })?;
    let text = read_text(&r, MAX_PREVIEW_BYTES)?;
    let table =
        preview::read_columns(&text, format, x, &ys, MAX_FILE_ROWS).map_err(|e| match e {
            ColumnsError::TooManyRows { rows, limit } => format!(
                "`{}` has {rows} rows; a chart reads at most {limit}. Aggregate the data into a \
                 smaller file first ({}), or pass a summarized inline `series`.",
                r.display,
                if commands {
                    "for example with a run_command script that writes a summary CSV"
                } else {
                    "for example with write_file"
                }
            ),
            ColumnsError::Invalid(e) => format!("`{}`: {e}", r.display),
        })?;
    let rows = table.rows.len() as u32;
    let mut series: Vec<ChartSeries> = ys
        .iter()
        .map(|name| ChartSeries {
            name: (*name).to_owned(),
            points: Vec::new(),
        })
        .collect();
    for (x, values) in table.rows {
        let x = match x {
            XCell::Number(n) => ChartX::Number(n),
            XCell::Text(t) => ChartX::Text(t),
        };
        // An empty cell stays as a point without a value: lines break there (`finish`
        // drops it for the other chart types).
        for (s, y) in series.iter_mut().zip(values) {
            s.points.push(ChartPoint { x: x.clone(), y });
        }
    }
    Ok((series, r.display, rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::paths::tests::tree;
    use serde_json::json;

    #[test]
    fn canvas_schema_requires_title_and_html() {
        let schema = (def(SHOW_CANVAS).unwrap().parameters)();
        assert_eq!(schema["required"], json!(["title", "html"]));
        let html = schema["properties"]["html"]["description"]
            .as_str()
            .unwrap();
        assert!(html.contains("512 KB"), "{html}");
        assert_eq!(def(SHOW_CANVAS).unwrap().access, ToolAccess::ReadOnly);
    }

    #[test]
    fn schema_offers_file_fields_only_when_allowed() {
        let inline = parameters(false);
        assert!(inline["properties"].get("data_file").is_none());
        assert!(inline["properties"].get("series").is_some());
        let file = parameters(true);
        for k in ["data_file", "x_column", "y_columns"] {
            assert!(file["properties"].get(k).is_some(), "{k}");
        }
        assert_eq!(inline["type"], "object");
    }

    #[test]
    fn file_charts_snapshot_the_rows() {
        let t = tree();
        let ws = t.base.join("ws");
        std::fs::write(ws.join("d.csv"), "day,a,b\nMon,1,10\nTue,2,\nWed,3,30\n").unwrap();
        let args = json!({
            "type": "line", "title": "Daily", "data_file": "d.csv",
            "x_column": "day", "y_columns": ["a", "b"]
        });
        let spec = build(&args, Some(&t.roots), false).unwrap();
        assert_eq!(spec.series.len(), 2);
        assert_eq!(spec.series[0].points.len(), 3);
        assert_eq!(
            spec.series[1].points.len(),
            3,
            "the empty cell is kept, in file order"
        );
        assert_eq!(spec.series[1].points[1].x, ChartX::Text("Tue".into()));
        assert_eq!(spec.series[1].points[1].y, None, "the empty cell is a gap");
        let summary = chart::summary(&spec);
        assert!(
            summary.contains(
                "- b: 2 point(s), 1 missing (drawn as a break in the line), min 10, max 30"
            ),
            "{summary}"
        );
        assert_eq!(
            spec.source,
            ChartSource::File {
                path: "d.csv".into(),
                rows: 3
            }
        );
        // The spec is a snapshot: editing the file afterwards changes nothing in it.
        let before = serde_json::to_string(&spec).unwrap();
        std::fs::write(ws.join("d.csv"), "day,a,b\nMon,9,9\n").unwrap();
        assert_eq!(serde_json::to_string(&spec).unwrap(), before);
    }

    #[test]
    fn file_input_is_checked() {
        let t = tree();
        let ws = t.base.join("ws");
        let base = |extra: Value| {
            let mut a = json!({ "type": "bar", "title": "t" });
            a.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            a
        };
        let file = json!({ "data_file": "d.csv", "x_column": "x", "y_columns": ["y"] });
        let e = build(&base(file.clone()), None, false).unwrap_err();
        assert!(e.contains("needs native tools"), "{e}");
        let e = build(
            &base(json!({ "data_file": "../out/secret.txt", "x_column": "x", "y_columns": ["y"] })),
            Some(&t.roots),
            false,
        )
        .unwrap_err();
        assert!(!e.contains(t.base.to_str().unwrap()), "no host paths: {e}");
        std::fs::write(ws.join("notes.txt"), "x").unwrap();
        let e = build(
            &base(json!({ "data_file": "notes.txt", "x_column": "x", "y_columns": ["y"] })),
            Some(&t.roots),
            false,
        )
        .unwrap_err();
        assert!(e.contains(".csv"), "{e}");
        let body: String = std::iter::once("x,y\n".to_owned())
            .chain((0..=MAX_FILE_ROWS).map(|i| format!("{i},{i}\n")))
            .collect();
        std::fs::write(ws.join("d.csv"), body).unwrap();
        // Without run_command offered, the advice is write_file or inline values...
        let e = build(&base(file.clone()), Some(&t.roots), false).unwrap_err();
        assert!(e.contains("5001 rows") && e.contains("inline"), "{e}");
        assert!(e.contains("write_file"), "{e}");
        assert!(!e.contains("run_command"), "not offered: {e}");
        // ...and with it offered, aggregating with a command.
        let e = build(&base(file.clone()), Some(&t.roots), true).unwrap_err();
        assert!(e.contains("5001 rows") && e.contains("inline"), "{e}");
        assert!(
            e.contains("run_command") && !e.contains("write_file"),
            "offered: {e}"
        );
        let e = build(
            &base(json!({ "series": [], "data_file": "d.csv" })),
            Some(&t.roots),
            false,
        )
        .unwrap_err();
        assert!(e.contains("not both"), "{e}");
        let e = build(
            &base(json!({ "data_file": "d.csv", "x_column": "x", "y_columns": ["y", "y"] })),
            Some(&t.roots),
            false,
        )
        .unwrap_err();
        assert!(e.contains("twice"), "{e}");
    }

    #[test]
    fn file_pies_and_bars_need_one_row_per_category() {
        let t = tree();
        let ws = t.base.join("ws");
        // Un-aggregated: `region` repeats.
        std::fs::write(
            ws.join("sales.csv"),
            "region,amount\nNorth-Secret,2\nSouth,5\nNorth-Secret,3\n",
        )
        .unwrap();
        for kind in ["pie", "bar"] {
            let args = json!({
                "type": kind, "title": "Sales", "data_file": "sales.csv",
                "x_column": "region", "y_columns": ["amount"]
            });
            let e = build(&args, Some(&t.roots), false).unwrap_err();
            assert!(e.contains("Aggregate first"), "{kind}: {e}");
            assert!(!e.contains("North-Secret"), "{kind}: no file values: {e}");
        }
        let line = json!({
            "type": "line", "title": "Sales", "data_file": "sales.csv",
            "x_column": "region", "y_columns": ["amount"]
        });
        assert!(build(&line, Some(&t.roots), false).is_ok());
    }
}
