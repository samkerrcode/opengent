//! Terminal output. Model output, tool names, arguments and server-supplied text are
//! untrusted: written to a terminal they are stripped of control characters and escape
//! sequences, so a tool can't disguise what an approval prompt asks for or rewrite earlier
//! lines. Piped stdout and `--json` pass through unmodified (JSON escapes control
//! characters itself).

use std::io::{IsTerminal, Write};

/// Longest argument preview shown in an approval prompt.
const MAX_ARGS_PREVIEW: usize = 2_000;
/// Longest file path shown on its own line in one.
const MAX_PATH_PREVIEW: usize = 300;
/// Longest arguments shown whole: a call that must be seen in full (`run_command`) and is
/// longer than this can't be approved on a terminal.
pub const MAX_ARGS_WHOLE: usize = 20_000;

/// Removes control characters (C0, DEL, C1 — which covers ESC and CSI, so no escape
/// sequence survives), bidirectional controls that reorder how text displays, and the
/// Unicode line and paragraph separators some terminals break lines on. `\n` and `\t` are
/// kept for multi-line text; single-line text (names, ids, argument previews) also loses
/// invisible characters, so two names that look the same are the same.
pub fn sanitize(s: &str, multiline: bool) -> String {
    s.chars()
        .filter(|&c| {
            let layout = multiline && (c == '\n' || c == '\t');
            (layout || !c.is_control())
                && !is_bidi_control(c)
                && !matches!(c, '\u{2028}' | '\u{2029}')
                && (multiline || !is_invisible(c))
        })
        .collect()
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Soft hyphen, zero-width characters, invisible operators, the byte-order mark and tag
/// characters.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}')
}

/// Sanitized for a terminal, else unchanged.
pub fn for_stream(s: &str, terminal: bool, multiline: bool) -> String {
    if terminal {
        sanitize(s, multiline)
    } else {
        s.to_owned()
    }
}

/// `server/tool` as shown to the user.
pub fn tool_label(server: Option<&str>, tool: &str) -> String {
    match server {
        Some(s) => format!("{}/{}", sanitize(s, false), sanitize(tool, false)),
        None => sanitize(tool, false),
    }
}

/// The approval question for a tool call. Every untrusted part is sanitized; arguments are
/// shown as compact JSON (strings stay escaped) and truncated, saying how much is hidden so
/// nobody approves a call believing they saw all of it. With `whole` (a shell command, where
/// a hidden tail could be anything) nothing is truncated: arguments longer than
/// `MAX_ARGS_WHOLE` characters give `Err(length)`, and the caller denies the call. `reads` is a
/// file the call reads for another tool: named on its own line, as the arguments may be cut.
pub fn approval_prompt(
    server: Option<&str>,
    tool: &str,
    arguments: &serde_json::Value,
    whole: bool,
    reads: Option<&str>,
) -> Result<String, usize> {
    let args = serde_json::to_string(arguments).unwrap_or_default();
    let mut preview = sanitize(&args, false);
    let total = preview.chars().count();
    if whole && total > MAX_ARGS_WHOLE {
        return Err(total);
    }
    if !whole {
        preview = cut(preview, MAX_ARGS_PREVIEW);
    }
    let reads = reads.map_or_else(String::new, |path| {
        let path = serde_json::to_string(path).unwrap_or_default();
        format!(
            "\n  reads: {}",
            cut(sanitize(&path, false), MAX_PATH_PREVIEW)
        )
    });
    Ok(format!(
        "\nAllow tool {}?{reads}\n  arguments: {preview}\n  [y] allow once   [N] deny: ",
        tool_label(server, tool)
    ))
}

/// `text`, or its first `max` characters and how many more there are.
fn cut(text: String, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text;
    }
    format!(
        "{}… ({} more characters not shown)",
        text.chars().take(max).collect::<String>(),
        total - max
    )
}

/// Whether both stdin and stderr are terminals, i.e. someone can answer a prompt.
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Writes a line to stderr, sanitized when stderr is a terminal.
pub fn note(msg: &str) {
    let terminal = std::io::stderr().is_terminal();
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{}", for_stream(msg, terminal, true));
}

/// Writes a command's result to stdout. `print!` panics when stdout is a closed pipe
/// (`| head`); here that is not an error — nobody is left to read the rest.
pub fn out(text: &str) -> crate::Result<()> {
    let mut stdout = std::io::stdout().lock();
    match stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(crate::CliError::Failed(
            format!("couldn't write the output: {e}"),
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_and_controls_are_removed() {
        let hostile = "ok\x1b[2K\x1b[1A\rDeleted\x07\u{9b}31m\u{202e}txt.exe\u{0}";
        let clean = sanitize(hostile, false);
        assert!(!clean.chars().any(|c| c.is_control()), "{clean:?}");
        assert!(!clean.contains('\u{202e}'));
        assert_eq!(clean, "ok[2K[1ADeleted31mtxt.exe");
        assert_eq!(sanitize("a\nb\tc\r", true), "a\nb\tc");
        assert_eq!(sanitize("a\nb", false), "ab");
    }

    #[test]
    fn invisible_and_line_breaking_characters_are_removed() {
        // Arabic letter mark (bidi), line/paragraph separators: never shown.
        assert_eq!(sanitize("a\u{61c}b\u{2028}c\u{2029}d", true), "abcd");
        // A name can't hide characters; prose keeps joiners (emoji sequences).
        let name = "re\u{200b}ad\u{feff}\u{ad}\u{2060}\u{e0041}";
        assert_eq!(sanitize(name, false), "read");
        assert_eq!(tool_label(Some("f\u{200d}s"), name), "fs/read");
        assert_eq!(sanitize("a\u{200d}b", true), "a\u{200d}b");
    }

    #[test]
    fn approval_prompt_neutralizes_names_and_arguments() {
        let args = serde_json::json!({ "path": "/tmp/x\u{1b}[8m hidden \u{1b}[0m", "n": 1 });
        let prompt = approval_prompt(
            Some("fs\u{1b}]0;title\u{7}"),
            "rm\r\u{1b}[2Kread",
            &args,
            false,
            None,
        )
        .unwrap();
        assert!(!prompt.contains('\u{1b}') && !prompt.contains('\r') && !prompt.contains('\u{7}'));
        assert!(
            prompt.contains("Allow tool fs]0;title/rm[2Kread?"),
            "{prompt}"
        );
        // JSON keeps the escape visible as text rather than executing it.
        assert!(prompt.contains("\\u001b[8m hidden"), "{prompt}");
        let long = serde_json::json!({ "x": "a".repeat(5_000) });
        let prompt = approval_prompt(None, "t", &long, false, None).unwrap();
        assert!(prompt.chars().count() < MAX_ARGS_PREVIEW + 150);
        // `{"x":"` + 5000 + `"}` = 5008 characters.
        assert!(
            prompt.contains("(3008 more characters not shown)"),
            "{prompt}"
        );
    }

    #[test]
    fn a_file_read_for_another_tool_is_named_even_when_the_arguments_are_cut() {
        let args = serde_json::json!({ "title": "a".repeat(5_000), "z_file": "d.csv" });
        let prompt = approval_prompt(
            None,
            "show_chart",
            &args,
            false,
            Some("d\u{1b}[2K\u{202e}.csv"),
        )
        .unwrap();
        assert!(prompt.contains("\n  reads: \"d"), "{prompt}");
        assert!(!prompt.contains('\u{1b}') && !prompt.contains('\u{202e}'));
        let long = approval_prompt(None, "t", &args, false, Some(&"p".repeat(5_000))).unwrap();
        assert!(long.chars().count() < MAX_ARGS_PREVIEW + MAX_PATH_PREVIEW + 200);
    }

    #[test]
    fn whole_prompts_never_hide_part_of_the_call() {
        // A command whose dangerous part sits past the usual preview is shown in full.
        let cmd = format!("echo {}; rm -rf ~/important", "a".repeat(3_000));
        let args = serde_json::json!({ "command": cmd });
        let prompt = approval_prompt(None, "run_command", &args, true, None).unwrap();
        assert!(prompt.contains("rm -rf ~/important"), "shown whole");
        assert!(!prompt.contains("not shown"));
        // Too long to show in full (`{"command":""}` adds 14): no prompt, so no blind approval.
        let huge = serde_json::json!({ "command": "a".repeat(MAX_ARGS_WHOLE) });
        assert_eq!(
            approval_prompt(None, "run_command", &huge, true, None),
            Err(MAX_ARGS_WHOLE + 14)
        );
    }

    #[test]
    fn piped_output_is_unmodified() {
        assert_eq!(for_stream("a\x1b[1mb", false, true), "a\x1b[1mb");
        assert_eq!(for_stream("a\x1b[1mb", true, true), "a[1mb");
    }
}
