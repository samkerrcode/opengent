//! Decides how the text attachments of a new message are sent (#301): whole, as a preview of a
//! file the model reads with its tools, or cut to what fits.
//!
//! Decided once, when the message is sent, and stored in its attachment blocks
//! (`domain::SentForm`): history renders from there, so what was sent stays the same whatever
//! the chat's model, settings and tools are later (#155). `compaction` can still shorten a
//! long file in an old message; a preview is never longer than what that leaves.

use super::context::{
    first_chars, MAX_ATTACHMENT_CHARS, SHORT_ATTACHMENT_CHARS, SHORT_ATTACHMENT_SLACK,
};
use crate::native::preview::{self, Format};

/// A file longer than this goes as a preview where the model can read the rest, or than a
/// `WINDOW_SHARE`th of the context window if that is less. Starting values, like the others
/// here (#296 lists the tests to settle them).
const LARGE_TEXT_CHARS: usize = MAX_ATTACHMENT_CHARS;
/// The same for tables and other structured data: their rows are better handled by tools than
/// read, and a preview says more about them.
const LARGE_DATA_CHARS: usize = 20_000;
const WINDOW_SHARE: usize = 4;
/// Characters a token stands for in the app's estimate (`context::estimate_tokens`).
const TOKEN_CHARS: usize = 3;
/// What a file's tag and note take, besides its text.
const TAG_CHARS: usize = 300;
/// A file up to this long is never made a preview: that would be no shorter.
const MIN_LARGE_CHARS: usize = SHORT_ATTACHMENT_CHARS + SHORT_ATTACHMENT_SLACK;
/// The least room all files of a message are given together, however full the window is.
const MIN_ROOM_CHARS: usize = SHORT_ATTACHMENT_CHARS;

/// One text attachment of the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct File {
    pub chars: usize,
    /// See `is_data`.
    pub data: bool,
    /// The model has tools to read it with, and it is where they can reach it.
    pub readable: bool,
    /// The user asked for the file itself.
    pub in_full: bool,
}

/// How one file is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Whole,
    /// A preview of at most this many characters.
    Preview(usize),
    /// Its first characters.
    Start(usize),
}

/// The longest file sent whole to a model that could read it with tools instead. Mirrored by
/// the composer (`largeLimit` in `src/lib/attachments.ts`); both are pinned to
/// `src/lib/attachment-limits.json`.
pub fn large_limit(data: bool, window: u32) -> usize {
    let most = if data {
        LARGE_DATA_CHARS
    } else {
        LARGE_TEXT_CHARS
    };
    most.min(window as usize / WINDOW_SHARE * TOKEN_CHARS)
        .max(MIN_LARGE_CHARS)
}

/// Whether a file holds structured data, going by its name as `preview_data` does.
pub fn is_data(name: &str) -> bool {
    Format::from_name(name).is_some()
}

/// Chooses a form for each of a message's text attachments, in order. `room` is the tokens
/// left for them in a `window` of this size, with everything else in the request that can't
/// be left out.
pub fn choose(files: &[File], window: u32, room: u64) -> Vec<Form> {
    let room = usize::try_from(room)
        .unwrap_or(usize::MAX)
        .saturating_mul(TOKEN_CHARS);
    let mut previews: Vec<bool> = files
        .iter()
        .map(|f| f.readable && !f.in_full && f.chars > large_limit(f.data, window))
        .collect();
    // Too much together: the largest go first. Half the room, since a run that has tools also
    // needs some for what they return.
    let total = |previews: &[bool]| -> usize {
        let sizes = files.iter().zip(previews).map(|(f, preview)| {
            let most = if *preview {
                SHORT_ATTACHMENT_CHARS
            } else {
                MAX_ATTACHMENT_CHARS
            };
            f.chars.min(most) + TAG_CHARS
        });
        sizes.sum()
    };
    while total(&previews) > room / 2 {
        let largest = (0..files.len())
            .filter(|&i| !previews[i] && files[i].readable && !files[i].in_full)
            .filter(|&i| files[i].chars > MIN_LARGE_CHARS)
            // The first of two as large.
            .max_by_key(|&i| (files[i].chars, std::cmp::Reverse(i)));
        match largest {
            Some(i) => previews[i] = true,
            None => break,
        }
    }

    // What still goes as itself gets what fits: a quarter of the room is kept, so that the
    // chat before this message isn't pushed out altogether.
    let mut left = (room / 4 * 3)
        .saturating_sub(files.len() * TAG_CHARS)
        .max(MIN_ROOM_CHARS);
    let preview = SHORT_ATTACHMENT_CHARS.min(left / files.len().max(1));
    left -= preview * previews.iter().filter(|p| **p).count();
    let mut forms = vec![Form::Preview(preview); files.len()];
    // Shortest first, each up to an equal share of what is left, so only long ones are cut.
    let mut whole: Vec<usize> = (0..files.len()).filter(|&i| !previews[i]).collect();
    whole.sort_by_key(|&i| files[i].chars);
    for (n, &i) in whole.iter().enumerate() {
        let share = left / (whole.len() - n);
        let chars = files[i].chars.min(MAX_ATTACHMENT_CHARS).min(share);
        left -= chars;
        forms[i] = if chars < files[i].chars {
            Form::Start(chars)
        } else {
            Form::Whole
        };
    }
    forms
}

/// What a preview says of a file, in at most `max` characters: a table's columns, size and
/// first rows, as `preview_data` reports them, or the first lines of anything else.
pub fn preview_text(name: &str, text: &str, max: usize) -> String {
    let table = Format::from_name(name).and_then(|f| preview::preview(text, f).ok());
    if let Some(table) = table.filter(|t| !t.columns.is_empty()) {
        let said = table.render_within(max);
        // Longer only where `max` is too small for a table's outline.
        if said.chars().count() <= max {
            return said;
        }
    }
    let head = first_chars(text, max);
    if head.len() == text.len() {
        return head.to_owned();
    }
    // Whole lines, unless that leaves out most of it.
    match head.rfind('\n').filter(|&at| at >= head.len() / 2) {
        Some(at) => head[..at].to_owned(),
        None => head.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::compaction::tests::Rng;
    use super::*;

    const ROOMY: u64 = 150_000;
    const WINDOW: u32 = 200_000;

    fn file(chars: usize) -> File {
        File {
            chars,
            data: false,
            readable: true,
            in_full: false,
        }
    }

    fn is_preview(f: &Form) -> bool {
        matches!(f, Form::Preview(_))
    }

    #[test]
    fn only_large_files_the_model_can_read_become_previews() {
        let one = |f: File| choose(&[f], WINDOW, ROOMY)[0];
        assert_eq!(one(file(60_000)), Form::Whole);
        assert_eq!(one(file(60_001)), Form::Preview(2_000));
        let data = File {
            data: true,
            ..file(20_001)
        };
        assert_eq!(one(data), Form::Preview(2_000));
        assert_eq!(
            one(File {
                chars: 20_000,
                ..data
            }),
            Form::Whole
        );
        // Not where it can't, or where the user wants the file itself.
        for f in [
            File {
                readable: false,
                ..file(90_000)
            },
            File {
                in_full: true,
                ..file(90_000)
            },
        ] {
            assert_eq!(one(f), Form::Start(60_000));
            assert_eq!(one(File { chars: 50_000, ..f }), Form::Whole);
        }
    }

    /// Pinned with the composer's `largeLimit`, which says what will be sent as a preview.
    #[test]
    fn limits_match_the_ui() {
        #[derive(serde::Deserialize)]
        struct Case {
            name: String,
            window: u32,
            limit: usize,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../../../src/lib/attachment-limits.json"))
                .unwrap();
        assert!(cases.len() > 5);
        for c in cases {
            let limit = large_limit(is_data(&c.name), c.window);
            assert_eq!(limit, c.limit, "{} at {}", c.name, c.window);
        }
    }

    #[test]
    fn the_largest_files_go_first_when_they_are_too_much_together() {
        // 72,000 characters are half the room; each file alone is small enough.
        let files = [40_000, 50_000, 10_000, 50_000].map(file);
        let forms = choose(&files, WINDOW, 48_000);
        assert_eq!(
            forms,
            [
                Form::Whole,
                Form::Preview(2_000),
                Form::Whole,
                Form::Preview(2_000),
            ]
        );
        // The one the user wants whole stays, and the others make room for it.
        let mut files = files;
        files[1].in_full = true;
        let forms = choose(&files, WINDOW, 40_000);
        assert_eq!(forms[1], Form::Whole);
        assert!(is_preview(&forms[0]) && is_preview(&forms[3]));
    }

    #[test]
    fn without_tools_only_the_long_files_are_cut_and_equally() {
        let unread = |chars| File {
            readable: false,
            ..file(chars)
        };
        let forms = choose(&[30_000, 1_000, 40_000].map(unread), 8_192, 5_000);
        assert_eq!(forms[1], Form::Whole);
        let Form::Start(a) = forms[0] else {
            panic!("{forms:?}")
        };
        let Form::Start(b) = forms[2] else {
            panic!("{forms:?}")
        };
        assert!(a.abs_diff(b) <= 1 && a > 2_000, "{a} {b}");
    }

    /// Whatever is attached, the files fit the room they are given.
    #[test]
    fn what_is_sent_always_fits() {
        for seed in 0..2_000 {
            let mut rng = Rng(seed);
            let files: Vec<File> = (0..1 + rng.below(20))
                .map(|_| File {
                    chars: rng.below(120_000) as usize,
                    data: rng.chance(30),
                    readable: rng.chance(70),
                    in_full: rng.chance(20),
                })
                .collect();
            let window = 2_000 + rng.below(300_000) as u32;
            let room = rng.below(u64::from(window) / 4 * 3);
            let forms = choose(&files, window, room);
            assert_eq!(forms.len(), files.len());
            let mut sent = 0;
            for (f, form) in files.iter().zip(&forms) {
                sent += match *form {
                    Form::Whole => f.chars,
                    Form::Start(chars) => {
                        assert!(chars < f.chars, "seed {seed}");
                        chars
                    }
                    Form::Preview(chars) => {
                        assert!(f.readable && !f.in_full, "seed {seed}");
                        assert!(chars <= SHORT_ATTACHMENT_CHARS && chars < f.chars);
                        chars
                    }
                };
            }
            let most = (room as usize * 3).max(MIN_ROOM_CHARS);
            assert!(sent <= most, "seed {seed}: {sent} of {most}");
        }
    }

    #[test]
    fn text_previews_end_at_a_line() {
        let text = "a line of text\n".repeat(1_000);
        let p = preview_text("a.log", &text, 2_000);
        assert!(p.ends_with("a line of text") && p.chars().count() > 1_900);
        // One long line is cut where the room ends, between characters.
        let p = preview_text("min.js", &"é漢😀".repeat(2_000), 2_000);
        assert_eq!(p.chars().count(), 2_000);
        assert_eq!(preview_text("a.txt", "short", 2_000), "short");
    }

    #[test]
    fn tables_are_described() {
        let mut csv = String::from("day,region,amount\n");
        for i in 0..9_000 {
            csv.push_str(&format!("2026-01-01,north,{i}\n"));
        }
        let p = preview_text("sales.csv", &csv, 2_000);
        assert!(p.contains("Rows: 9000") && p.contains("- amount (integer)"));
        assert!(p.contains(r#"["2026-01-01","north","0"]"#), "{p}");
        // JSON that isn't a table, and a damaged one, show their start.
        for (name, text) in [("a.json", "{\"a\": 1}"), ("b.json", "[{\"a\": 1}, oops")] {
            assert_eq!(preview_text(name, text, 2_000), text);
        }
    }

    #[test]
    fn a_wide_table_still_fits() {
        let names: Vec<String> = (0..400)
            .map(|i| format!("{}{i}", "long name ".repeat(12)))
            .collect();
        let cells = vec!["x".repeat(500); 400];
        let row = format!("{}\n", cells.join(","));
        let csv = format!("{}\n{}", names.join(","), row.repeat(6));
        for max in [2_000, 700, 200, 20] {
            let p = preview_text("wide.csv", &csv, max);
            assert!(p.chars().count() <= max, "{max}: {}", p.chars().count());
        }
        let p = preview_text("wide.csv", &csv, 2_000);
        assert!(p.contains("Columns (400):") && p.contains("more columns"));
        assert!(p.contains("of the columns listed:\n[\"xxx"), "{p}");
    }
}
