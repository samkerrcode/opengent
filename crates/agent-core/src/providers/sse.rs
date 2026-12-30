//! Incremental Server-Sent Events parser. Fed arbitrary byte chunks (which may split lines,
//! events, or UTF-8 sequences), yields complete events. Comments and unknown fields are ignored.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Default for [`SseParser::max_event_bytes`].
const DEFAULT_MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub struct SseParser {
    buf: Vec<u8>,
    current: SseEvent,
    has_data: bool,
    /// Limit on the bytes held for one event (the fields read so far plus the line being
    /// read), however it is split into lines and chunks; protects against unbounded growth.
    pub max_event_bytes: usize,
}

impl Default for SseParser {
    fn default() -> Self {
        Self {
            buf: Vec::new(),
            current: SseEvent::default(),
            has_data: false,
            max_event_bytes: DEFAULT_MAX_EVENT_BYTES,
        }
    }
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `chunk` and returns every event completed by it.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, SseError> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            self.check_size(pos)?;
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let mut line = &line[..line.len() - 1];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            let line = std::str::from_utf8(line).map_err(|_| SseError::InvalidUtf8)?;
            if let Some(ev) = self.handle_line(line) {
                out.push(ev);
            }
        }
        // What is left is the start of a line whose end hasn't arrived.
        self.check_size(self.buf.len())?;
        Ok(out)
    }

    /// Fails if the current event and `line_bytes` more of it are over the limit.
    fn check_size(&self, line_bytes: usize) -> Result<(), SseError> {
        let event = self.current.event.as_ref().map_or(0, String::len);
        if self.current.data.len() + event + line_bytes > self.max_event_bytes {
            return Err(SseError::TooLarge);
        }
        Ok(())
    }

    fn handle_line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            if !self.has_data && self.current.event.is_none() {
                return None;
            }
            self.has_data = false;
            let mut ev = std::mem::take(&mut self.current);
            // Spec: strip the single trailing newline added after each data line.
            if ev.data.ends_with('\n') {
                ev.data.pop();
            }
            return Some(ev);
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "data" => {
                self.current.data.push_str(value);
                self.current.data.push('\n');
                self.has_data = true;
            }
            "event" => self.current.event = Some(value.to_owned()),
            _ => {} // id, retry, unknown fields: ignored
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SseError {
    #[error("SSE event exceeded size limit")]
    TooLarge,
    #[error("SSE stream contained invalid UTF-8")]
    InvalidUtf8,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(input: &[u8], split: usize) -> Vec<SseEvent> {
        let mut p = SseParser::new();
        let mut out = Vec::new();
        for chunk in input.chunks(split.max(1)) {
            out.extend(p.feed(chunk).unwrap());
        }
        out
    }

    const STREAM: &[u8] = b": keep-alive\n\
        event: message\ndata: {\"a\":1}\n\n\
        data: line one\ndata: line two\n\n\
        data:no-space\r\n\r\n\
        data: [DONE]\n\n";

    #[test]
    fn parses_events_identically_at_every_split_size() {
        let expected = vec![
            SseEvent {
                event: Some("message".into()),
                data: "{\"a\":1}".into(),
            },
            SseEvent {
                event: None,
                data: "line one\nline two".into(),
            },
            SseEvent {
                event: None,
                data: "no-space".into(),
            },
            SseEvent {
                event: None,
                data: "[DONE]".into(),
            },
        ];
        for split in 1..=STREAM.len() {
            assert_eq!(parse_all(STREAM, split), expected, "split={split}");
        }
    }

    #[test]
    fn multibyte_utf8_split_across_chunks() {
        let input = "data: héllo → 世界\n\n".as_bytes();
        for split in 1..=input.len() {
            let evs = parse_all(input, split);
            assert_eq!(evs.len(), 1);
            assert_eq!(evs[0].data, "héllo → 世界");
        }
    }

    #[test]
    fn rejects_oversized_event() {
        let mut p = SseParser::new();
        p.max_event_bytes = 16;
        assert_eq!(
            p.feed(b"data: 0123456789012345678901234567890"),
            Err(SseError::TooLarge)
        );
    }

    /// Feeds `input` in chunks of `split` bytes under a limit of `max` bytes per event.
    fn feed_limited(input: &[u8], split: usize, max: usize) -> Result<Vec<SseEvent>, SseError> {
        let mut p = SseParser::new();
        p.max_event_bytes = max;
        let mut out = Vec::new();
        for chunk in input.chunks(split) {
            out.extend(p.feed(chunk)?);
        }
        Ok(out)
    }

    #[test]
    fn rejects_an_oversized_event_however_it_is_split() {
        let one_line = format!("data: {}\n\n", "x".repeat(64));
        let many_lines = format!("{}\n", "data: 01234567\n".repeat(8));
        let empty_lines = format!("{}\n", "data\n".repeat(64));
        let long_name = format!("event: {}\ndata: 0123456789\n\n", "x".repeat(20));
        for input in [one_line, many_lines, empty_lines, long_name] {
            for split in 1..=input.len() {
                assert_eq!(
                    feed_limited(input.as_bytes(), split, 32),
                    Err(SseError::TooLarge),
                    "split={split} input={input:?}"
                );
            }
        }
    }

    #[test]
    fn an_unfinished_line_counts_with_the_event_up_to_the_exact_limit() {
        let mut p = SseParser::new();
        p.max_event_bytes = 16;
        // Holds 9 bytes: the value and its newline.
        assert_eq!(p.feed(b"data: 12345678\n"), Ok(vec![]));
        // 7 more reach the limit; the next fails without waiting for the line to end.
        assert_eq!(p.feed(b"data: x"), Ok(vec![]));
        assert_eq!(p.feed(b"y"), Err(SseError::TooLarge));
    }

    #[test]
    fn the_limit_applies_to_each_event_not_the_stream_or_chunk() {
        let input = "event: a\ndata: 0123\ndata: 4567\n\n".repeat(20);
        for split in 1..=input.len() {
            let events = feed_limited(input.as_bytes(), split, 32).unwrap();
            assert_eq!(events.len(), 20, "split={split}");
            assert!(events.iter().all(|e| e.data == "0123\n4567"));
        }
    }

    #[test]
    fn default_limit_stops_many_lines_and_allows_a_large_event() {
        let line = format!("data: {}\n", "x".repeat(1024 * 1024));
        let mut p = SseParser::new();
        for _ in 0..3 {
            assert_eq!(p.feed(line.as_bytes()), Ok(vec![]));
        }
        let events = p.feed(b"\n").unwrap();
        assert_eq!(events[0].data.len(), 3 * 1024 * 1024 + 2);

        for _ in 0..3 {
            assert_eq!(p.feed(line.as_bytes()), Ok(vec![]));
        }
        assert_eq!(p.feed(line.as_bytes()), Err(SseError::TooLarge));
    }

    #[test]
    fn blank_lines_without_data_produce_nothing() {
        assert!(parse_all(b"\n\n\n: c\n\n", 3).is_empty());
    }
}
