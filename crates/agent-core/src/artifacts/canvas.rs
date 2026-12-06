//! `canvas.v1`: one self-contained HTML document `show_canvas` stores. The app never puts it
//! in its own page: the desktop host serves it only to a sandboxed frame, at a URL carrying
//! a token minted when the user starts it, under a CSP that blocks every network request.
//! So validation here is about size and shape, not content.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use super::chart::text_field;
use super::MAX_TITLE_CHARS;

/// Version of the stored canvas. Bump it (and teach the app to run it) on a breaking change.
pub const CANVAS_VERSION: u32 = 1;
/// Largest `html`, in bytes (UTF-8).
pub const MAX_HTML_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct CanvasSpec {
    pub title: String,
    /// The document as the model wrote it.
    pub html: String,
}

/// Checks a `show_canvas` call. `Err` texts are tool errors for the model.
pub(crate) fn build(args: &Value) -> Result<CanvasSpec, String> {
    let args = args.as_object().ok_or("the arguments must be an object")?;
    let title = text_field(args, "title", MAX_TITLE_CHARS)?
        .ok_or_else(|| "`title` is required".to_owned())?;
    let html = match args.get("html") {
        Some(Value::String(s)) => s,
        None | Some(Value::Null) => return Err("`html` is required".into()),
        Some(_) => return Err("`html` must be a string".into()),
    };
    if html.trim().is_empty() {
        return Err("`html` is empty".into());
    }
    if html.len() > MAX_HTML_BYTES {
        return Err(format!(
            "`html` is {} KB; a canvas takes at most {} KB. Make it smaller: shorter code, \
             fewer or smaller embedded images, or less embedded data.",
            html.len().div_ceil(1024),
            MAX_HTML_BYTES / 1024
        ));
    }
    Ok(CanvasSpec {
        title,
        html: html.clone(),
    })
}

/// What the model learns about the canvas it made. It never sees the canvas run.
pub fn summary(spec: &CanvasSpec) -> String {
    format!(
        "Saved the canvas \"{}\" ({} KB) and showed it to the user below this tool call. It runs \
         only when the user starts it, and you can't see it running or get anything back from it.",
        spec.title,
        spec.html.len().div_ceil(1024)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_a_titled_document() {
        let spec = build(&json!({ "title": "  Tip\ncalculator ", "html": "<p>hi</p>" })).unwrap();
        assert_eq!(spec.title, "Tip calculator", "one clean line");
        assert_eq!(spec.html, "<p>hi</p>", "kept as written");
        let s = summary(&spec);
        assert!(s.contains("\"Tip calculator\" (1 KB)"), "{s}");
        assert!(
            !s.contains("<p>"),
            "the summary never repeats the html: {s}"
        );
    }

    #[test]
    fn empty_or_missing_input_is_refused() {
        for (args, want) in [
            (json!({ "html": "<p>x</p>" }), "`title` is required"),
            (
                json!({ "title": " ", "html": "<p>x</p>" }),
                "`title` is required",
            ),
            (json!({ "title": "t" }), "`html` is required"),
            (json!({ "title": "t", "html": null }), "`html` is required"),
            (json!({ "title": "t", "html": "" }), "`html` is empty"),
            (json!({ "title": "t", "html": " \n\t " }), "`html` is empty"),
            (
                json!({ "title": "t", "html": 5 }),
                "`html` must be a string",
            ),
            (json!("<p>x</p>"), "must be an object"),
        ] {
            let e = build(&args).unwrap_err();
            assert!(e.contains(want), "{args}: {e}");
        }
        let long = "x".repeat(MAX_TITLE_CHARS + 1);
        let e = build(&json!({ "title": long, "html": "<p>x</p>" })).unwrap_err();
        assert!(e.contains("longer than 120"), "{e}");
    }

    #[test]
    fn the_size_limit_counts_bytes() {
        let at_limit = "a".repeat(MAX_HTML_BYTES);
        assert!(build(&json!({ "title": "t", "html": at_limit })).is_ok());
        let over = "a".repeat(MAX_HTML_BYTES + 1);
        let e = build(&json!({ "title": "t", "html": over })).unwrap_err();
        assert!(e.contains("513 KB") && e.contains("at most 512 KB"), "{e}");
        // Multi-byte characters count by their encoded size.
        let wide = "é".repeat(MAX_HTML_BYTES / 2 + 1);
        assert!(build(&json!({ "title": "t", "html": wide })).is_err());
    }
}
