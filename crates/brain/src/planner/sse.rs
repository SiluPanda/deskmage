//! Incremental parsers for streamed bodies: server-sent events and JSON
//! lines. Chunk boundaries never matter, including those inside a line
//! break or a UTF-8 sequence.

use super::PlannerError;

/// The longest line accepted.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// The most data one event may carry, over all its `data` lines.
const MAX_EVENT: usize = 16 * 1024 * 1024;

/// Splits bytes into lines on LF, CRLF or a lone CR.
#[derive(Default)]
struct Lines {
    buf: Vec<u8>,
    /// The last byte was a CR, so an LF right after it ends no line.
    after_cr: bool,
}

impl Lines {
    fn push(&mut self, bytes: &[u8], mut line: impl FnMut(&[u8])) -> Result<(), PlannerError> {
        for &b in bytes {
            match b {
                b'\n' if self.after_cr => self.after_cr = false,
                b'\n' | b'\r' => {
                    self.after_cr = b == b'\r';
                    line(&self.buf);
                    self.buf.clear();
                }
                _ => {
                    self.after_cr = false;
                    if self.buf.len() == MAX_LINE {
                        return Err(PlannerError::Protocol(format!(
                            "a line longer than {MAX_LINE} bytes"
                        )));
                    }
                    self.buf.push(b);
                }
            }
        }
        Ok(())
    }

    /// The unterminated last line, if any.
    fn finish(&mut self) -> Option<Vec<u8>> {
        (!self.buf.is_empty()).then(|| std::mem::take(&mut self.buf))
    }
}

fn utf8(line: &[u8]) -> Result<&str, PlannerError> {
    std::str::from_utf8(line).map_err(|_| PlannerError::Protocol("a line is not UTF-8".into()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    /// `message` unless the event names itself.
    pub event: String,
    pub data: String,
}

/// A `text/event-stream` parser, per the HTML living standard: `data`
/// lines join with LF, a blank line dispatches, comments, `id` and
/// `retry` are ignored, and a leading BOM is skipped.
#[derive(Default)]
pub(crate) struct Sse {
    lines: Lines,
    started: bool,
    event: String,
    data: String,
    has_data: bool,
}

impl Sse {
    pub(crate) fn push(&mut self, bytes: &[u8], out: &mut Vec<Event>) -> Result<(), PlannerError> {
        let mut bytes = bytes;
        if !self.started && !bytes.is_empty() {
            self.started = true;
            bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        }
        let mut bad = None;
        let (event, data, has_data) = (&mut self.event, &mut self.data, &mut self.has_data);
        self.lines.push(bytes, |line| {
            if bad.is_none()
                && let Err(e) = Self::line(line, event, data, has_data, out)
            {
                bad = Some(e);
            }
        })?;
        bad.map_or(Ok(()), Err)
    }

    /// End of the body. A last event without its blank line still counts
    /// (some servers end that way).
    pub(crate) fn finish(&mut self, out: &mut Vec<Event>) -> Result<(), PlannerError> {
        if let Some(line) = self.lines.finish() {
            Self::line(
                &line,
                &mut self.event,
                &mut self.data,
                &mut self.has_data,
                out,
            )?;
        }
        Self::line(
            b"",
            &mut self.event,
            &mut self.data,
            &mut self.has_data,
            out,
        )
    }

    fn line(
        line: &[u8],
        event: &mut String,
        data: &mut String,
        has_data: &mut bool,
        out: &mut Vec<Event>,
    ) -> Result<(), PlannerError> {
        if line.is_empty() {
            if *has_data {
                let name = if event.is_empty() {
                    "message"
                } else {
                    event.as_str()
                };
                out.push(Event {
                    event: name.to_string(),
                    data: std::mem::take(data),
                });
            }
            event.clear();
            data.clear();
            *has_data = false;
            return Ok(());
        }
        if line[0] == b':' {
            return Ok(());
        }
        let line = utf8(line)?;
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => *event = value.to_string(),
            "data" => {
                if data.len() + usize::from(*has_data) + value.len() > MAX_EVENT {
                    return Err(PlannerError::Protocol(format!(
                        "an event longer than {MAX_EVENT} bytes"
                    )));
                }
                if *has_data {
                    data.push('\n');
                }
                data.push_str(value);
                *has_data = true;
            }
            _ => {}
        }
        Ok(())
    }
}

/// JSON lines (`application/x-ndjson`): one value per line, blank lines
/// skipped.
#[derive(Default)]
pub(crate) struct JsonLines {
    lines: Lines,
}

impl JsonLines {
    pub(crate) fn push(&mut self, bytes: &[u8], out: &mut Vec<String>) -> Result<(), PlannerError> {
        let mut bad = None;
        self.lines.push(bytes, |line| match utf8(line) {
            Ok(l) if !l.trim().is_empty() => out.push(l.to_string()),
            Ok(_) => {}
            Err(e) => {
                bad.get_or_insert(e);
            }
        })?;
        bad.map_or(Ok(()), Err)
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<String>) -> Result<(), PlannerError> {
        if let Some(line) = self.lines.finish() {
            let l = utf8(&line)?;
            if !l.trim().is_empty() {
                out.push(l.to_string());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_that_never_ends_is_refused_at_its_cap() {
        let mut p = Sse::default();
        let mut out = Vec::new();
        // Lines well under the line cap, with no blank line to end the
        // event: its data would grow without end.
        let line = format!("data: {}\n", "x".repeat(1 << 20));
        let mut refused = None;
        for i in 0..(MAX_EVENT >> 20) + 2 {
            if let Err(e) = p.push(line.as_bytes(), &mut out) {
                refused = Some((i, e));
                break;
            }
        }
        let (i, e) = refused.expect("refused");
        assert!(i >= (MAX_EVENT >> 20) - 1, "refused early, at line {i}");
        assert!(
            matches!(e, PlannerError::Protocol(ref m) if m.contains("event longer")),
            "{e}"
        );
        assert!(out.is_empty());
        // Events under it pass, joined as ever.
        let mut p = Sse::default();
        p.push(b"data: a\ndata: b\n\n", &mut out).unwrap();
        assert_eq!(out[0].data, "a\nb");
    }

    fn events(chunks: &[&[u8]]) -> Vec<Event> {
        let mut p = Sse::default();
        let mut out = Vec::new();
        for c in chunks {
            p.push(c, &mut out).unwrap();
        }
        p.finish(&mut out).unwrap();
        out
    }

    fn ev(event: &str, data: &str) -> Event {
        Event {
            event: event.into(),
            data: data.into(),
        }
    }

    #[test]
    fn events_parse_by_the_standard() {
        let body = "\u{feff}: a comment\nevent: message_start\ndata: {\"a\":1}\n\n\
                    data: first\ndata:second\nid: 7\nretry: 100\n\n\
                    data\n\nevent: ignored without data\n\n\
                    data: [DONE]\n\n";
        assert_eq!(
            events(&[body.as_bytes()]),
            [
                ev("message_start", "{\"a\":1}"),
                ev("message", "first\nsecond"),
                ev("message", ""),
                ev("message", "[DONE]"),
            ]
        );
    }

    #[test]
    fn any_split_and_any_line_break_give_the_same_events() {
        let body = "event: e\r\ndata: h\u{e9}llo\r\n\r\ndata: x\ry\r\rdata: last\n\n".as_bytes();
        let want = events(&[body]);
        assert_eq!(
            want,
            [
                ev("e", "h\u{e9}llo"),
                ev("message", "x"),
                ev("message", "last")
            ]
        );
        // `y` has no colon: a field named "y", ignored.
        for a in 0..body.len() {
            for b in a..body.len() {
                assert_eq!(
                    events(&[&body[..a], &body[a..b], &body[b..]]),
                    want,
                    "{a} {b}"
                );
            }
        }
    }

    #[test]
    fn a_last_event_without_its_blank_line_still_counts() {
        assert_eq!(events(&[b"data: tail"]), [ev("message", "tail")]);
        assert_eq!(events(&[b"data: tail\n"]), [ev("message", "tail")]);
    }

    #[test]
    fn json_lines_skip_blanks_and_keep_split_lines_whole() {
        let body = "{\"a\":1}\n\n{\"b\":\"\u{e9}\"}\r\n{\"c\":3}".as_bytes();
        for cut in 0..body.len() {
            let mut p = JsonLines::default();
            let mut out = Vec::new();
            p.push(&body[..cut], &mut out).unwrap();
            p.push(&body[cut..], &mut out).unwrap();
            p.finish(&mut out).unwrap();
            assert_eq!(
                out,
                ["{\"a\":1}", "{\"b\":\"\u{e9}\"}", "{\"c\":3}"],
                "{cut}"
            );
        }
    }

    #[test]
    fn broken_utf8_is_an_error() {
        let mut p = Sse::default();
        assert!(p.push(b"data: \xff\n\n", &mut Vec::new()).is_err());
    }
}
