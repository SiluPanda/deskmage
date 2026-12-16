//! Newline-delimited messages, read with a size limit.

use std::io;

use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// The longest message line read: an observation of a busy page fits.
pub const MAX_LINE: usize = 16 << 20;

#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    /// One line, without its `\n` or `\r\n`.
    Text(String),
    /// A line over the limit. It was skipped, not kept in memory.
    TooLong,
}

/// The next line, or `None` at the end of the input. A last line without
/// a terminator still counts.
pub async fn read_line<R: AsyncBufRead + Unpin>(r: &mut R, max: usize) -> io::Result<Option<Line>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    let mut any = false;
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            if !any {
                return Ok(None);
            }
            break;
        }
        any = true;
        let newline = chunk.iter().position(|&b| b == b'\n');
        let part = &chunk[..newline.unwrap_or(chunk.len())];
        if !too_long {
            if buf.len() + part.len() > max {
                too_long = true;
                buf = Vec::new();
            } else {
                buf.extend_from_slice(part);
            }
        }
        let used = newline.map_or(chunk.len(), |i| i + 1);
        r.consume(used);
        if newline.is_some() {
            break;
        }
    }
    if too_long {
        return Ok(Some(Line::TooLong));
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(Line::Text(String::from_utf8_lossy(&buf).into_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn lines_are_split_bounded_and_resynchronized() {
        let input: &[u8] = b"one\r\ntwo\n0123456789abcdef\nthree\nlast";
        // A tiny buffer, so lines arrive across several reads.
        let mut r = BufReader::with_capacity(4, input);
        let mut got = Vec::new();
        while let Some(l) = read_line(&mut r, 10).await.unwrap() {
            got.push(l);
        }
        assert_eq!(
            got,
            [
                Line::Text("one".into()),
                Line::Text("two".into()),
                Line::TooLong,
                Line::Text("three".into()),
                Line::Text("last".into()),
            ]
        );
    }
}
