//! Glob patterns for picking files: `*` (any run of characters within a
//! path segment), `?` (one character), `[abc]` / `[a-z]` / `[!abc]` (a
//! class), and `**` as a whole segment (any number of segments, none
//! included). Matching is on `/`-separated relative paths, case-sensitive.

/// Is `pattern` well formed? (Classes must close.)
pub fn glob_valid(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err("a glob is empty".into());
    }
    for seg in pattern.split('/') {
        if seg.contains("**") && seg != "**" {
            return Err(format!(
                "`**` must be a whole path segment, as in `docs/**/*.md` (got {seg:?})"
            ));
        }
        let mut chars = seg.chars();
        while let Some(c) = chars.next() {
            if c == '[' && !chars.by_ref().any(|c| c == ']') {
                return Err(format!("unclosed `[` in {pattern:?}"));
            }
        }
    }
    Ok(())
}

/// Does `path` (relative, `/`-separated) match `pattern`?
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match_segments(&pat, &segs)
}

fn match_segments(pat: &[&str], segs: &[&str]) -> bool {
    match pat.split_first() {
        None => segs.is_empty(),
        Some((&"**", rest)) => (0..=segs.len()).any(|skip| match_segments(rest, &segs[skip..])),
        Some((p, rest)) => match segs.split_first() {
            Some((s, srest)) => match_segment(p, s) && match_segments(rest, srest),
            None => false,
        },
    }
}

fn match_segment(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    // Iterative wildcard matching with one backtrack point for `*`.
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    star = Some((pi, ti));
                    pi += 1;
                    continue;
                }
                '?' => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                '[' => {
                    if let Some((matched, next)) = class(&p, pi, t[ti])
                        && matched
                    {
                        pi = next;
                        ti += 1;
                        continue;
                    }
                }
                c if c == t[ti] => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star {
            Some((sp, st)) => {
                pi = sp + 1;
                ti = st + 1;
                star = Some((sp, st + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// Match `c` against the class starting at `p[start] == '['`: whether it
/// matched, and the index after the closing `]`.
fn class(p: &[char], start: usize, c: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    let negate = matches!(p.get(i), Some('!' | '^'));
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == ']' && !first {
            return Some((matched != negate, i + 1));
        }
        first = false;
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            if p[i] <= c && c <= p[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if p[i] == c {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stars_classes_and_double_stars() {
        let yes = [
            ("*.csv", "a.csv"),
            ("*.csv", ".csv"),
            ("report-??.pdf", "report-07.pdf"),
            ("img_[0-9]*.jpeg", "img_4711.jpeg"),
            ("[!.]*", "notes"),
            ("**/*.md", "README.md"),
            ("**/*.md", "docs/a/b/c.md"),
            ("docs/**", "docs/a/b"),
            ("docs/**/x.txt", "docs/x.txt"),
            ("a*b*c", "abbbc"),
            ("*", "with space.txt"),
        ];
        for (p, s) in yes {
            assert!(glob_valid(p).is_ok(), "{p}");
            assert!(glob_match(p, s), "{p} should match {s}");
        }
        let no = [
            ("*.csv", "a.csv.bak"),
            ("*.csv", "dir/a.csv"),
            ("report-??.pdf", "report-7.pdf"),
            ("[!.]*", ".hidden"),
            ("img_[0-9]*", "img_x1"),
            ("docs/**/x.txt", "other/x.txt"),
            ("a*b*c", "abcd"),
        ];
        for (p, s) in no {
            assert!(!glob_match(p, s), "{p} should not match {s}");
        }
    }

    #[test]
    fn malformed_globs_are_refused_with_why() {
        assert!(glob_valid("").is_err());
        assert!(glob_valid("a[bc").unwrap_err().contains("unclosed"));
        assert!(
            glob_valid("**.md")
                .unwrap_err()
                .contains("whole path segment")
        );
        assert!(glob_valid("[]]x").is_ok(), "a leading ] is a member");
        assert!(glob_match("[]]x", "]x"));
    }
}
