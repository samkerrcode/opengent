//! Exporting a canvas as an `.html` file (`export_canvas`). The page is read from storage,
//! never taken from the webview, and written byte for byte to the path the native save
//! dialog returned. Nothing about tokens, isolation or the `artifact` scheme is involved:
//! exporting runs nothing, so it works whether or not isolation is enforced.

use std::io::{self, Write};
use std::path::Path;

use agent_core::artifacts::canvas::CANVAS_VERSION;
use agent_core::artifacts::ArtifactPayload;
use agent_core::domain::{ArtifactId, ChatId};
use agent_core::storage::{artifacts as repo, Db};
use agent_core::Error;

/// Longest file name offered, in characters, before `.html`.
const MAX_STEM_CHARS: usize = 80;
/// Offered when nothing is left of the title.
const FALLBACK_STEM: &str = "Canvas";

/// A canvas to export: the stored page and the file name the save dialog suggests.
pub struct Export {
    pub file_name: String,
    pub html: String,
}

/// Loads `artifact` of `chat` for export: refuses unless it is that chat's `canvas.v1`.
pub async fn load(db: &Db, chat: ChatId, artifact: ArtifactId) -> Result<Export, Error> {
    let stored = db.call(move |c| repo::get(c, chat, artifact)).await?;
    match stored.payload {
        ArtifactPayload::Canvas(spec) if stored.version == CANVAS_VERSION => Ok(Export {
            file_name: file_name(&spec.title),
            html: spec.html,
        }),
        _ => Err(Error::InvalidInput(
            "this artifact isn't a canvas this version can export".into(),
        )),
    }
}

/// Writes the page exactly as stored to the path the save dialog returned, used as given
/// (the dialog already asked before replacing a file). The page goes to a temp file beside it
/// first, and an existing file is replaced only once the whole page is on disk, so a failed
/// export leaves it as it was. A replaced file keeps its permission bits on Unix; otherwise
/// the file gets what the folder gives new files. A symlink at the path is replaced, not
/// written through. The error is the OS's reason alone: the card says what failed.
pub fn write(path: &Path, html: &str) -> Result<(), Error> {
    replace(path, html.as_bytes(), |_| Ok(())).map_err(|e| Error::Io(e.to_string()))
}

/// [`write`], with `before_swap` run on the finished temp file just before it replaces
/// `path` (tests make it fail).
fn replace(
    path: &Path,
    bytes: &[u8],
    before_swap: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let not_a_file = || io::Error::new(io::ErrorKind::InvalidInput, "that isn't a file path");
    let parent = path.parent().ok_or_else(not_a_file)?;
    let name = path.file_name().ok_or_else(not_a_file)?.to_string_lossy();
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    #[cfg(unix)]
    let mode = std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.permissions().mode() & 0o7777
        });
    let swapped = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        }
        before_swap(&tmp)?;
        std::fs::rename(&tmp, path)
    })();
    if swapped.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    swapped
}

/// `<title>.html`, made safe as a file name on macOS and Windows: no path separators or
/// characters either system refuses, no control characters or the common invisible format
/// characters [`is_invisible`] lists (a bidi override could make the name read differently in
/// the dialog), no leading dot (hidden on macOS) or trailing dot or space (dropped by
/// Windows), not a Windows device name, and at most [`MAX_STEM_CHARS`] characters before the
/// extension. A title that already ends in `.html` or `.htm` (any case) doesn't get a second
/// extension. This is only the suggested name: the path the user picks is used as given.
pub fn file_name(title: &str) -> String {
    let mut cleaned = String::with_capacity(title.len());
    let mut space = false;
    for c in title.chars() {
        if is_invisible(c) {
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            space = true;
            continue;
        }
        if space && !cleaned.is_empty() {
            cleaned.push(' ');
        }
        space = false;
        cleaned.push(if forbidden(c) { '-' } else { c });
    }
    let edge = |c: char| c == '.' || c.is_whitespace();
    let mut stem = without_html_extension(cleaned.trim_end_matches(edge))
        .trim_matches(edge)
        .to_owned();
    if is_device_name(&stem) {
        stem.insert(0, '_');
    }
    // Trimmed again after the cut, which can end the name on a space or dot.
    let cut: String = stem.chars().take(MAX_STEM_CHARS).collect();
    match cut.trim_end_matches(edge) {
        "" => format!("{FALLBACK_STEM}.html"),
        stem => format!("{stem}.html"),
    }
}

/// `name` without one trailing `.html` or `.htm`, in any case.
fn without_html_extension(name: &str) -> &str {
    for ext in [".html", ".htm"] {
        let Some(at) = name.len().checked_sub(ext.len()) else {
            continue;
        };
        if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(ext) {
            return &name[..at];
        }
    }
    name
}

fn forbidden(c: char) -> bool {
    matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// Format characters that draw nothing or reorder text: zero-width spaces and joiners,
/// direction marks, embeddings, overrides and isolates, word joiners and invisible
/// operators, the byte-order mark, and the Mongolian vowel separator.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

/// Windows refuses these as file names whatever the extension (`CON.html`, `nul.txt.html`).
fn is_device_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem).trim_end();
    let upper = base.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            upper.strip_prefix(prefix).is_some_and(|n| {
                (n.len() == 1 && n.as_bytes()[0].is_ascii_digit()) || matches!(n, "¹" | "²" | "³")
            })
        })
}

#[cfg(test)]
mod tests {
    use agent_core::artifacts::{CanvasSpec, ChartSource, ChartSpec, ChartType};
    use agent_core::storage::chats;

    use super::*;
    use crate::canvas::tests::block_on;

    #[test]
    fn file_names_keep_readable_titles() {
        assert_eq!(file_name("Tip calculator"), "Tip calculator.html");
        assert_eq!(file_name("Física — simulación"), "Física — simulación.html");
        assert_eq!(file_name("v1.2 demo"), "v1.2 demo.html");
    }

    #[test]
    fn file_names_drop_what_the_file_system_refuses() {
        assert_eq!(
            file_name("a/b\\c:d*e?f\"g<h>i|j"),
            "a-b-c-d-e-f-g-h-i-j.html"
        );
        assert_eq!(file_name("../../etc/passwd"), "-..-etc-passwd.html");
        assert_eq!(file_name("  lots \t of\n\nspace  "), "lots of space.html");
        assert_eq!(file_name(".hidden"), "hidden.html");
        assert_eq!(file_name("trailing. . "), "trailing.html");
        assert_eq!(file_name("a\u{0}b\u{1b}c"), "a b c.html");
        assert_eq!(file_name(""), "Canvas.html");
        assert_eq!(file_name(" . \u{200B} "), "Canvas.html");
    }

    #[test]
    fn file_names_have_no_invisible_or_reordering_characters() {
        // A right-to-left override would make the rest of the name read backwards.
        assert_eq!(file_name("Game\u{202E}lmth.exe"), "Gamelmth.exe.html");
        assert_eq!(
            file_name("a\u{200B}b\u{2066}c\u{FEFF}d\u{00AD}e"),
            "abcde.html"
        );
    }

    #[test]
    fn file_names_get_one_html_extension() {
        assert_eq!(file_name("Calculator.html"), "Calculator.html");
        assert_eq!(file_name("Demo.HTML"), "Demo.html");
        assert_eq!(file_name("Game.htm"), "Game.html");
        assert_eq!(file_name("Game.htm. "), "Game.html");
        assert_eq!(file_name("page.html.html"), "page.html.html");
        assert_eq!(file_name("Notes.htmlx"), "Notes.htmlx.html");
        assert_eq!(file_name(".html"), "Canvas.html");
        assert_eq!(file_name("CON.html"), "_CON.html");
        assert_eq!(file_name("é.html"), "é.html");
    }

    #[test]
    fn file_names_avoid_windows_device_names() {
        for stem in [
            "CON", "con", "Aux", "NUL", "nul.txt", "COM1", "lpt9", "COM²",
        ] {
            assert_eq!(file_name(stem), format!("_{stem}.html"), "{stem}");
        }
        for stem in ["Console", "COM10", "LPT", "Conway's life"] {
            assert_eq!(file_name(stem), format!("{stem}.html"), "{stem}");
        }
    }

    #[test]
    fn file_names_are_bounded_and_end_cleanly_after_the_cut() {
        let long = "x".repeat(MAX_STEM_CHARS + 50);
        assert_eq!(file_name(&long).chars().count(), MAX_STEM_CHARS + 5);
        let ends_on_space = format!("{} tail", "y".repeat(MAX_STEM_CHARS - 1));
        assert_eq!(
            file_name(&ends_on_space),
            format!("{}.html", "y".repeat(MAX_STEM_CHARS - 1))
        );
        let wide = "é".repeat(MAX_STEM_CHARS * 2);
        assert_eq!(file_name(&wide).chars().count(), MAX_STEM_CHARS + 5);
        // The device-name prefix counts towards the limit.
        let device = format!("nul.{}", "z".repeat(MAX_STEM_CHARS));
        let name = file_name(&device);
        assert_eq!(name.chars().count(), MAX_STEM_CHARS + 5, "{name}");
        assert!(name.starts_with("_nul."), "{name}");
    }

    #[test]
    fn file_names_are_stable_when_cleaned_again() {
        for title in [
            "a/b",
            " .x. ",
            "CON",
            "Game\u{202E}exe",
            "\t\tTabs\t",
            "x.htm",
        ] {
            let once = file_name(title);
            let stem = once.strip_suffix(".html").unwrap();
            assert_eq!(file_name(stem), once, "{title:?}");
        }
    }

    async fn chat_with(payload: ArtifactPayload) -> (Db, ChatId, ArtifactId) {
        let db = Db::in_memory().unwrap();
        let (chat, id) = db
            .call(move |c| {
                let chat = chats::create_chat(c, "t")?.id;
                Ok((chat, repo::insert(c, chat, &payload)?))
            })
            .await
            .unwrap();
        (db, chat, id)
    }

    const PAGE: &str = "<!doctype html>\r\n<meta charset=utf-8><p>héllo\u{0}</p>\n";

    fn canvas(title: &str) -> ArtifactPayload {
        ArtifactPayload::Canvas(CanvasSpec {
            title: title.into(),
            html: PAGE.into(),
        })
    }

    #[test]
    fn loads_the_stored_page_and_its_file_name() {
        block_on(async {
            let (db, chat, id) = chat_with(canvas("Tip: calculator")).await;
            let export = load(&db, chat, id).await.unwrap();
            assert_eq!(export.html, PAGE);
            assert_eq!(export.file_name, "Tip- calculator.html");
        });
    }

    #[test]
    fn refuses_other_chats_unknown_ids_and_other_kinds() {
        block_on(async {
            let (db, chat, id) = chat_with(canvas("c")).await;
            let other = db
                .call(|c| Ok(chats::create_chat(c, "o")?.id))
                .await
                .unwrap();
            let e = load(&db, other, id).await.err().expect("refused");
            assert!(matches!(e, Error::NotFound(_)), "{e}");
            let e = load(&db, chat, ArtifactId::new())
                .await
                .err()
                .expect("refused");
            assert!(matches!(e, Error::NotFound(_)), "{e}");

            let chart = ArtifactPayload::Chart(ChartSpec {
                chart_type: ChartType::Line,
                title: "t".into(),
                x_label: None,
                y_label: None,
                unit: None,
                series: vec![],
                source: ChartSource::Inline,
            });
            let (db, chat, id) = chat_with(chart).await;
            let e = load(&db, chat, id).await.err().expect("refused");
            assert!(e.to_string().contains("isn't a canvas"), "{e}");

            // A deleted chat's canvas can't be exported.
            let (db, chat, id) = chat_with(canvas("c")).await;
            db.call(move |c| chats::delete_chat(c, chat)).await.unwrap();
            assert!(load(&db, chat, id).await.is_err());
        });
    }

    #[test]
    fn writes_the_page_byte_for_byte_and_replaces_a_confirmed_file() {
        let dir = std::env::temp_dir().join(format!("og-canvas-export-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("page.html");
        std::fs::write(
            &path,
            "an older, longer file that the dialog asked to replace",
        )
        .unwrap();
        write(&path, PAGE).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), PAGE.as_bytes());

        let e = write(&dir.join("missing").join("page.html"), PAGE).expect_err("no such folder");
        assert!(matches!(e, Error::Io(_)), "{e}");
        assert!(
            !e.to_string().contains("canvas"),
            "the card adds the context: {e}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_failed_replacement_keeps_the_original_file() {
        let dir = std::env::temp_dir().join(format!("og-canvas-export-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("page.html");
        std::fs::write(&path, "the page the user already had").unwrap();
        let mut staged = None;
        let e = replace(&path, PAGE.as_bytes(), |tmp| {
            // The whole page is written before anything is replaced.
            assert_eq!(std::fs::read(tmp).unwrap(), PAGE.as_bytes());
            assert_eq!(
                std::fs::read(&path).unwrap(),
                b"the page the user already had"
            );
            staged = Some(tmp.to_path_buf());
            Err(io::Error::other("the disk is full"))
        })
        .expect_err("failed");
        assert_eq!(e.to_string(), "the disk is full");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"the page the user already had"
        );
        assert!(!staged.unwrap().exists(), "the temp file is removed");
        assert_eq!(entries(&dir), ["page.html"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("og-canvas-export-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("page.html");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        write(&path, PAGE).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o640);
        assert_eq!(entries(&dir), ["page.html"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
