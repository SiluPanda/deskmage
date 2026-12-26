//! Tier 0: instant commands.
//!
//! A small, closed grammar of navigation and editing commands that needs no
//! model: "scroll down a lot", "next tab", "undo", "go to github.com",
//! "open Safari", "type Hello, world!", "stop". An utterance matches only
//! **as a whole**. Anything with more in it ("scroll down and open the
//! second link") belongs to the planner, so the grammar never takes half
//! of a request. Matching takes microseconds.
//!
//! The grammar decides *what* to do, never *whether* it is allowed. Its
//! actions run through the engine like any planner's, so the risk firewall
//! judges "close tab" or "press command q" exactly as it would if a model
//! had asked.
//!
//! For speech, [`Grammar::parse_partial`] tells a streaming recognizer,
//! word by word, which of three cases holds:
//! * the transcript so far is a whole command;
//! * it could still become one;
//! * it cannot. In that case the planner can start before the end of
//!   speech.
//!
//! The answer is monotone: no prefix of a command reads as
//! [`Partial::NoMatch`].

use deskmage_core::action::Action;
use deskmage_core::keys::{KEY_CHARS, KeyCombo};
use serde::Serialize;

/// Which modifier shortcuts use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyStyle {
    /// ⌘ (macOS).
    #[default]
    Mac,
    /// Ctrl (Windows, Linux).
    Pc,
}

impl KeyStyle {
    /// This system's.
    pub const HERE: KeyStyle = if cfg!(target_os = "macos") {
        KeyStyle::Mac
    } else {
        KeyStyle::Pc
    };
}

/// What an instant command asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Instant {
    /// Run these actions, through the engine and its firewall.
    Run(Vec<Action>),
    /// Stop whatever is running, now.
    Stop,
    Pause,
    Resume,
    /// Repeat the last batch that ran.
    Again,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstantMatch {
    /// The rule that matched (for telemetry).
    pub rule: &'static str,
    pub command: Instant,
}

/// Where a partial transcript stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Partial {
    /// A whole command already (more words may still change which).
    Complete(InstantMatch),
    /// Not yet a command, but more words could make it one.
    Prefix,
    /// Cannot become a command: hand it to the planner.
    NoMatch,
}

/// One word of the utterance.
#[derive(Clone, Debug)]
struct Word {
    /// Lowercased, edge punctuation removed.
    lower: String,
    /// Original case, edge punctuation removed.
    text: String,
    /// Byte span of the raw token, punctuation included.
    start: usize,
    end: usize,
}

const EDGE_PUNCT: &[char] = &[
    '.', ',', '!', '?', ';', ':', '"', '\'', '“', '”', '‘', '’', '(', ')', '…',
];

fn words(s: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(b)) => {
                let text = s[b..i].trim_matches(EDGE_PUNCT);
                if !text.is_empty() {
                    out.push(Word {
                        lower: text.to_lowercase(),
                        text: text.to_string(),
                        start: b,
                        end: i,
                    });
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// `w` spells `p` exactly.
fn is_phrase<S: AsRef<str>>(w: &[Word], p: &[S]) -> bool {
    w.len() == p.len() && w.iter().zip(p).all(|(a, b)| a.lower == b.as_ref())
}

/// `w` could still become `p`: all but its last word match, and the last
/// one is the start of the word it stands for.
fn phrase_prefix<S: AsRef<str>>(w: &[Word], p: &[S]) -> bool {
    let Some((last, init)) = w.split_last() else {
        return false;
    };
    w.len() <= p.len()
        && init.iter().zip(p).all(|(a, b)| a.lower == b.as_ref())
        && p[init.len()].as_ref().starts_with(last.lower.as_str())
}

/// Politeness around a command ("could you … please").
const LEADING: &[&[&str]] = &[
    &["please"],
    &["hey"],
    &["ok"],
    &["okay"],
    &["so"],
    &["um"],
    &["uh"],
    &["could", "you"],
    &["can", "you"],
    &["would", "you"],
    &["will", "you"],
];
const TRAILING: &[&[&str]] = &[
    &["please"],
    &["now"],
    &["thanks"],
    &["thank", "you"],
    &["for", "me"],
];

fn strip_leading(mut w: &[Word]) -> &[Word] {
    while let Some(p) = LEADING
        .iter()
        .find(|p| w.len() > p.len() && is_phrase(&w[..p.len()], p))
    {
        w = &w[p.len()..];
    }
    w
}

fn strip_trailing(mut w: &[Word]) -> &[Word] {
    while let Some(p) = TRAILING
        .iter()
        .find(|p| w.len() > p.len() && is_phrase(&w[w.len() - p.len()..], p))
    {
        w = &w[..w.len() - p.len()];
    }
    w
}

/// Words that are never part of an app name ("open the door" is not an
/// app, "open Safari please" opens Safari), unless an app catalog says
/// otherwise.
const FILLER: &[&str] = &[
    "the", "a", "an", "my", "your", "our", "and", "then", "to", "in", "on", "with", "for", "of",
    "from", "it", "this", "that", "me", "new", "all", "up", "some", "any", "file", "files",
    "folder", "link", "tab", "window", "page", "please", "thanks", "thank", "you", "now",
];

/// The file manager's own name on Linux and Windows, made of words that are
/// never part of another app's.
const FILE_MANAGER: &[&[&str]] = &[&["files"], &["file", "explorer"], &["file", "manager"]];

/// The longest app name "open X" takes without a catalog.
const MAX_FREE_APP_WORDS: usize = 3;
/// The longest app name a catalog holds.
const MAX_APP_WORDS: usize = 6;

/// Spoken words key combinations are made of, besides single characters
/// and F1–F20.
const KEY_WORDS: &[&str] = &[
    "cmd",
    "command",
    "ctrl",
    "control",
    "alt",
    "opt",
    "option",
    "shift",
    "fn",
    "return",
    "enter",
    "tab",
    "space",
    "escape",
    "esc",
    "delete",
    "backspace",
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    // "page up", "down arrow", "escape key".
    "page",
    "arrow",
    "key",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

const DIRS: [(&str, Dir); 4] = [
    ("up", Dir::Up),
    ("down", Dir::Down),
    ("left", Dir::Left),
    ("right", Dir::Right),
];

/// What a rule captured.
#[derive(Clone, Debug, Default)]
struct Caps {
    dir: Option<Dir>,
    /// Scroll distance in points.
    amount: Option<i32>,
    url: Option<String>,
    app: Option<String>,
    /// Byte span of captured text in the raw utterance…
    span: Option<(usize, usize)>,
    /// …and the text itself, exactly as written.
    text: Option<String>,
    combo: Option<KeyCombo>,
}

#[derive(Clone, Copy)]
enum P {
    /// One of these words.
    W(&'static [&'static str]),
    /// Optionally one of these words.
    O(&'static [&'static str]),
    /// up / down / left / right.
    Dir,
    /// An optional scroll amount ("a lot", "a little", "3 times"…). Ends
    /// a pattern.
    Amount,
    /// One URL-like word.
    Url,
    /// An app's name.
    App,
    /// The rest of the utterance, verbatim (at least one word).
    Text,
    /// One to four words naming a key combination. Ends a pattern.
    Combo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Every word must be used.
    Whole,
    /// Also succeed when the words run out (or the last one is cut short)
    /// while the pattern could still go on.
    Prefix,
}

struct Cx<'a> {
    mode: Mode,
    style: KeyStyle,
    apps: Option<&'a [AppName]>,
}

#[derive(Clone, Debug)]
struct AppName {
    /// Lowercased words of the name.
    words: Vec<String>,
    /// The app's own spelling.
    name: String,
}

/// The default scroll step, in points.
const STEP: i32 = 300;
/// "a lot", "way down".
const FAR: i32 = 1200;
/// "a little".
const NUDGE: i32 = 100;

const AMOUNT_PHRASES: &[(&[&str], i32)] = &[
    (&["a", "little", "bit"], NUDGE),
    (&["a", "tiny", "bit"], NUDGE),
    (&["a", "little"], NUDGE),
    (&["a", "bit"], NUDGE),
    (&["a", "lot"], FAR),
    (&["slightly"], NUDGE),
    (&["more"], STEP),
];

const NUMBER_WORDS: &[&str] = &[
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

/// A repeat count, 1–20.
fn number(w: &str) -> Option<i32> {
    let n = w.parse::<i32>().ok().or_else(|| {
        NUMBER_WORDS
            .iter()
            .position(|n| *n == w)
            .and_then(|i| i32::try_from(i).ok())
    })?;
    (1..=20).contains(&n).then_some(n)
}

/// The scroll amounts `w` starts with, and how many words each takes.
fn amounts(w: &[Word]) -> Vec<(usize, i32)> {
    let mut out = vec![(0, STEP)];
    for (p, v) in AMOUNT_PHRASES {
        if w.len() >= p.len() && is_phrase(&w[..p.len()], p) {
            out.push((p.len(), *v));
        }
    }
    if let Some(n) = w.first().and_then(|x| number(&x.lower)) {
        out.push((1, n * STEP));
        if w.get(1).is_some_and(|x| x.lower == "times") {
            out.push((2, n * STEP));
        }
    }
    out
}

/// `w` (all that is left) is the start of an amount.
fn amount_prefix(w: &[Word]) -> bool {
    AMOUNT_PHRASES.iter().any(|(p, _)| phrase_prefix(w, p))
        || match w {
            [n] => {
                number(&n.lower).is_some()
                    || NUMBER_WORDS.iter().any(|x| x.starts_with(n.lower.as_str()))
            }
            [n, unit] => number(&n.lower).is_some() && "times".starts_with(unit.lower.as_str()),
            _ => false,
        }
}

pub(crate) fn looks_like_url(w: &str) -> bool {
    if w.contains('@') {
        return false;
    }
    let rest = w
        .strip_prefix("https://")
        .or_else(|| w.strip_prefix("http://"))
        .unwrap_or(w);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => authority,
    };
    if host == "localhost" {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let ipv4 = labels.len() == 4 && labels.iter().all(|l| l.parse::<u8>().is_ok());
    ipv4 || (labels.len() >= 2
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        && labels
            .last()
            .is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())))
}

pub(crate) fn to_url(w: &str) -> String {
    let lower = w.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        w.to_string()
    } else if lower.starts_with("localhost") || lower.starts_with(|c: char| c.is_ascii_digit()) {
        format!("http://{w}")
    } else {
        format!("https://{w}")
    }
}

/// Could be the start of a URL still being spoken.
fn url_prefix(w: &str) -> bool {
    w.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-.:/?#=&_%~+".contains(&b))
}

/// A word that names part of a key combination; the last word of a
/// partial transcript may be the start of one.
fn key_word(w: &str, may_be_cut: bool) -> bool {
    let mut chars = w.chars();
    let single = matches!((chars.next(), chars.next()), (Some(c), None) if KEY_CHARS.contains(c));
    let function = w
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=20).contains(&n));
    single
        || function
        || KEY_WORDS.contains(&w)
        || (may_be_cut && KEY_WORDS.iter().any(|k| k.starts_with(w)))
}

/// Spoken key names ("command shift t", "page down", "down arrow") or a
/// written combo ("cmd+shift+t") → a combo.
fn combo(w: &[Word]) -> Option<KeyCombo> {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < w.len() {
        match (w[i].lower.as_str(), w.get(i + 1).map(|x| x.lower.as_str())) {
            ("page", Some(d @ ("up" | "down"))) => {
                parts.push(format!("page{d}"));
                i += 2;
            }
            ("arrow" | "key", _) => i += 1,
            (other, _) => {
                parts.push(other.to_string());
                i += 1;
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    parts.join("+").parse().ok()
}

/// The words as they were written.
fn spelled(w: &[Word]) -> String {
    let words: Vec<&str> = w.iter().map(|x| x.text.as_str()).collect();
    words.join(" ")
}

fn plain_name_word(w: &Word) -> bool {
    !FILLER.contains(&w.lower.as_str()) && !looks_like_url(&w.lower)
}

fn matches(pat: &[P], w: &[Word], caps: &mut Caps, cx: &Cx<'_>) -> bool {
    let Some((head, rest)) = pat.split_first() else {
        return w.is_empty();
    };
    if w.is_empty() {
        return cx.mode == Mode::Prefix || pat.iter().all(|p| matches!(p, P::O(_) | P::Amount));
    }
    let prefix = cx.mode == Mode::Prefix;
    // The last word of a partial transcript may be cut short.
    let cut = |list: &[&str]| {
        prefix && w.len() == 1 && list.iter().any(|x| x.starts_with(w[0].lower.as_str()))
    };
    let take = |n: usize, caps: &mut Caps, set: &dyn Fn(&mut Caps)| {
        let mut c = caps.clone();
        set(&mut c);
        let ok = matches(rest, &w[n..], &mut c, cx);
        if ok {
            *caps = c;
        }
        ok
    };
    match *head {
        P::W(list) => (list.contains(&w[0].lower.as_str()) && take(1, caps, &|_| {})) || cut(list),
        P::O(list) => {
            (list.contains(&w[0].lower.as_str()) && take(1, caps, &|_| {}))
                || cut(list)
                || matches(rest, w, caps, cx)
        }
        P::Dir => match DIRS.iter().find(|(s, _)| *s == w[0].lower) {
            Some(&(_, d)) => take(1, caps, &|c| c.dir = Some(d)),
            None => cut(&["up", "down", "left", "right"]),
        },
        P::Amount => {
            amounts(w)
                .into_iter()
                .rev()
                .any(|(n, v)| take(n, caps, &|c| c.amount = Some(v)))
                || (prefix && amount_prefix(w))
        }
        P::Url => {
            if looks_like_url(&w[0].lower) {
                let url = to_url(&w[0].text);
                take(1, caps, &|c| c.url = Some(url.clone()))
            } else {
                prefix && w.len() == 1 && url_prefix(&w[0].lower)
            }
        }
        P::App => match cx.apps {
            Some(apps) => {
                // Longest names first.
                for a in apps {
                    let n = a.words.len();
                    if w.len() >= n
                        && is_phrase(&w[..n], &a.words)
                        && take(n, caps, &|c| c.app = Some(a.name.clone()))
                    {
                        return true;
                    }
                }
                prefix && apps.iter().any(|a| phrase_prefix(w, &a.words))
            }
            None => {
                let files = FILE_MANAGER.iter().filter(|_| cx.style == KeyStyle::Pc);
                for own in files.clone() {
                    let n = own.len();
                    if w.len() >= n
                        && is_phrase(&w[..n], own)
                        && take(n, caps, &|c| c.app = Some(spelled(&w[..n])))
                    {
                        return true;
                    }
                }
                for n in 1..=MAX_FREE_APP_WORDS.min(w.len()) {
                    if !plain_name_word(&w[n - 1]) {
                        break;
                    }
                    if take(n, caps, &|c| c.app = Some(spelled(&w[..n]))) {
                        return true;
                    }
                }
                prefix
                    && (w.len() <= MAX_FREE_APP_WORDS
                        && w[..w.len() - 1].iter().all(plain_name_word)
                        || files.clone().any(|own| phrase_prefix(w, own)))
            }
        },
        P::Text => {
            let span = (w[0].start, w[w.len() - 1].end);
            take(w.len(), caps, &|c| c.span = Some(span))
        }
        P::Combo => {
            for n in (1..=4.min(w.len())).rev() {
                if let Some(k) = combo(&w[..n])
                    && take(n, caps, &|c| c.combo = Some(k))
                {
                    return true;
                }
            }
            prefix
                && w.len() <= 4
                && w.iter()
                    .enumerate()
                    .all(|(i, x)| key_word(&x.lower, i + 1 == w.len()))
        }
    }
}

type Build = fn(&Caps, KeyStyle) -> Option<Instant>;

struct Rule {
    name: &'static str,
    pat: &'static [P],
    build: Build,
}

fn key(style: KeyStyle, mac: &str, pc: &str) -> Option<Action> {
    let combo = match style {
        KeyStyle::Mac => mac,
        KeyStyle::Pc => pc,
    }
    .parse()
    .ok()?;
    Some(Action::Key {
        combo,
        target: None,
    })
}

macro_rules! keys {
    ($mac:literal, $pc:literal) => {
        |_: &Caps, s: KeyStyle| Some(Instant::Run(vec![key(s, $mac, $pc)?]))
    };
}

fn scroll(c: &Caps, n: i32) -> Option<Instant> {
    let (dx, dy) = match c.dir? {
        Dir::Down => (0, n),
        Dir::Up => (0, -n),
        Dir::Right => (n, 0),
        Dir::Left => (-n, 0),
    };
    Some(Instant::Run(vec![Action::Scroll {
        target: None,
        dx,
        dy,
    }]))
}

use P::{Amount, App, Combo, O, Text, Url, W};

/// What "mute" may name: the sound output, not an app's own.
const SOUND: &[&str] = &["sound", "audio", "volume", "speakers", "computer", "mac"];

/// Earlier rules win: "open new tab" is a tab, not an app called "new tab".
const RULES: &[Rule] = &[
    Rule {
        name: "stop",
        pat: &[
            W(&["stop", "cancel", "abort", "halt"]),
            O(&["it", "that", "everything"]),
        ],
        build: |_, _| Some(Instant::Stop),
    },
    Rule {
        name: "stop",
        pat: &[W(&["never"]), W(&["mind"])],
        build: |_, _| Some(Instant::Stop),
    },
    Rule {
        name: "stop",
        pat: &[W(&["nevermind"])],
        build: |_, _| Some(Instant::Stop),
    },
    Rule {
        name: "pause",
        pat: &[W(&["pause", "wait", "hold"]), O(&["it", "that", "on"])],
        build: |_, _| Some(Instant::Pause),
    },
    Rule {
        name: "resume",
        pat: &[W(&["resume", "unpause"])],
        build: |_, _| Some(Instant::Resume),
    },
    Rule {
        name: "resume",
        pat: &[W(&["keep", "carry"]), W(&["going", "on"])],
        build: |_, _| Some(Instant::Resume),
    },
    Rule {
        name: "again",
        pat: &[O(&["do"]), O(&["it", "that"]), W(&["again"])],
        build: |_, _| Some(Instant::Again),
    },
    Rule {
        name: "again",
        pat: &[W(&["repeat"]), O(&["it", "that"])],
        build: |_, _| Some(Instant::Again),
    },
    Rule {
        name: "again",
        pat: &[W(&["one"]), W(&["more"]), W(&["time"])],
        build: |_, _| Some(Instant::Again),
    },
    Rule {
        name: "mute",
        pat: &[W(&["mute"]), O(&["the", "my"]), O(SOUND)],
        build: |_, _| Some(Instant::Run(vec![Action::Mute { muted: true }])),
    },
    Rule {
        name: "unmute",
        pat: &[W(&["unmute"]), O(&["the", "my"]), O(SOUND)],
        build: |_, _| Some(Instant::Run(vec![Action::Mute { muted: false }])),
    },
    Rule {
        name: "mute",
        pat: &[W(&["turn"]), W(&["off"]), O(&["the", "my"]), W(SOUND)],
        build: |_, _| Some(Instant::Run(vec![Action::Mute { muted: true }])),
    },
    Rule {
        name: "mute",
        pat: &[W(&["turn"]), O(&["the", "my"]), W(SOUND), W(&["off"])],
        build: |_, _| Some(Instant::Run(vec![Action::Mute { muted: true }])),
    },
    Rule {
        name: "unmute",
        pat: &[W(&["turn"]), W(&["on"]), O(&["the", "my"]), W(SOUND)],
        build: |_, _| Some(Instant::Run(vec![Action::Mute { muted: false }])),
    },
    Rule {
        name: "unmute",
        pat: &[W(&["turn"]), O(&["the", "my"]), W(SOUND), W(&["on"])],
        build: |_, _| Some(Instant::Run(vec![Action::Mute { muted: false }])),
    },
    Rule {
        name: "undo",
        pat: &[W(&["undo"]), O(&["it", "that"])],
        build: keys!("cmd+z", "ctrl+z"),
    },
    Rule {
        name: "redo",
        pat: &[W(&["redo"]), O(&["it", "that"])],
        build: keys!("cmd+shift+z", "ctrl+y"),
    },
    Rule {
        name: "copy",
        pat: &[W(&["copy"]), O(&["it", "that", "this"])],
        build: keys!("cmd+c", "ctrl+c"),
    },
    Rule {
        name: "cut",
        pat: &[W(&["cut"]), O(&["it", "that", "this"])],
        build: keys!("cmd+x", "ctrl+x"),
    },
    Rule {
        name: "paste",
        pat: &[W(&["paste"]), O(&["it", "that", "this"])],
        build: keys!("cmd+v", "ctrl+v"),
    },
    Rule {
        name: "select_all",
        pat: &[W(&["select"]), W(&["all", "everything"])],
        build: keys!("cmd+a", "ctrl+a"),
    },
    Rule {
        name: "save",
        pat: &[W(&["save"]), O(&["it", "that", "this"])],
        build: keys!("cmd+s", "ctrl+s"),
    },
    Rule {
        name: "new_tab",
        pat: &[O(&["open"]), O(&["a"]), W(&["new"]), W(&["tab"])],
        build: keys!("cmd+t", "ctrl+t"),
    },
    Rule {
        name: "new_window",
        pat: &[O(&["open"]), O(&["a"]), W(&["new"]), W(&["window"])],
        build: keys!("cmd+n", "ctrl+n"),
    },
    Rule {
        name: "close_tab",
        pat: &[W(&["close"]), O(&["this", "the", "current"]), W(&["tab"])],
        build: keys!("cmd+w", "ctrl+w"),
    },
    Rule {
        name: "reopen_tab",
        pat: &[
            W(&["reopen", "restore"]),
            O(&["the"]),
            O(&["last"]),
            O(&["closed"]),
            W(&["tab"]),
        ],
        build: keys!("cmd+shift+t", "ctrl+shift+t"),
    },
    Rule {
        name: "next_tab",
        pat: &[
            O(&["go", "switch"]),
            O(&["to"]),
            O(&["the"]),
            W(&["next"]),
            W(&["tab"]),
        ],
        build: keys!("ctrl+tab", "ctrl+tab"),
    },
    Rule {
        name: "previous_tab",
        pat: &[
            O(&["go", "switch"]),
            O(&["to"]),
            O(&["the"]),
            W(&["previous", "prior"]),
            W(&["tab"]),
        ],
        build: keys!("ctrl+shift+tab", "ctrl+shift+tab"),
    },
    Rule {
        name: "back",
        pat: &[O(&["go"]), W(&["back"])],
        build: keys!("cmd+[", "alt+left"),
    },
    Rule {
        name: "forward",
        pat: &[O(&["go"]), W(&["forward", "forwards"])],
        build: keys!("cmd+]", "alt+right"),
    },
    Rule {
        name: "reload",
        pat: &[W(&["reload", "refresh"]), O(&["the", "this"]), O(&["page"])],
        build: keys!("cmd+r", "ctrl+r"),
    },
    Rule {
        name: "zoom_in",
        pat: &[W(&["zoom"]), W(&["in"])],
        build: keys!("cmd+=", "ctrl+="),
    },
    Rule {
        name: "zoom_out",
        pat: &[W(&["zoom"]), W(&["out"])],
        build: keys!("cmd+-", "ctrl+-"),
    },
    Rule {
        name: "zoom_reset",
        pat: &[W(&["reset"]), W(&["zoom"])],
        build: keys!("cmd+0", "ctrl+0"),
    },
    Rule {
        name: "zoom_reset",
        pat: &[W(&["actual"]), W(&["size"])],
        build: keys!("cmd+0", "ctrl+0"),
    },
    Rule {
        name: "page_down",
        pat: &[W(&["page"]), W(&["down"])],
        build: keys!("pagedown", "pagedown"),
    },
    Rule {
        name: "page_up",
        pat: &[W(&["page"]), W(&["up"])],
        build: keys!("pageup", "pageup"),
    },
    Rule {
        name: "top",
        pat: &[
            W(&["scroll", "go", "jump"]),
            O(&["to"]),
            O(&["the"]),
            W(&["top"]),
        ],
        build: keys!("cmd+up", "ctrl+home"),
    },
    Rule {
        name: "bottom",
        pat: &[
            W(&["scroll", "go", "jump"]),
            O(&["to"]),
            O(&["the"]),
            W(&["bottom", "end"]),
        ],
        build: keys!("cmd+down", "ctrl+end"),
    },
    Rule {
        name: "scroll",
        pat: &[W(&["scroll"]), W(&["way", "far"]), P::Dir],
        build: |c, _| scroll(c, FAR),
    },
    Rule {
        name: "scroll",
        pat: &[W(&["scroll"]), P::Dir, Amount],
        build: |c, _| scroll(c, c.amount.unwrap_or(STEP)),
    },
    // Only opens the find bar: typing into it waits for the user (or the
    // planner), since keys typed before it has focus would reach the page.
    Rule {
        name: "find",
        pat: &[
            W(&["find", "search"]),
            O(&["on", "in"]),
            O(&["the", "this"]),
            O(&["page"]),
        ],
        build: keys!("cmd+f", "ctrl+f"),
    },
    Rule {
        name: "type",
        pat: &[W(&["type"]), Text],
        build: |c, _| {
            Some(Instant::Run(vec![Action::Type {
                text: c.text.clone()?,
                clear_first: false,
                target: None,
            }]))
        },
    },
    Rule {
        name: "press",
        pat: &[W(&["press", "hit"]), O(&["the"]), Combo],
        build: |c, _| {
            Some(Instant::Run(vec![Action::Key {
                combo: c.combo?,
                target: None,
            }]))
        },
    },
    Rule {
        name: "navigate",
        pat: &[W(&["open", "visit", "go", "navigate"]), O(&["to"]), Url],
        build: |c, _| {
            Some(Instant::Run(vec![Action::Navigate {
                url: c.url.clone()?,
            }]))
        },
    },
    // The page opens in that app, if it is a browser. (On Windows it opens
    // in the default one.)
    Rule {
        name: "open_app_and_page",
        pat: &[
            W(&["open", "launch"]),
            App,
            W(&["and", "then"]),
            O(&["then"]),
            W(&["open", "visit", "go", "navigate"]),
            O(&["to"]),
            Url,
        ],
        build: |c, _| {
            let (name, url) = (c.app.clone()?, c.url.clone()?);
            Some(Instant::Run(vec![
                Action::OpenApp { name },
                Action::Navigate { url },
            ]))
        },
    },
    Rule {
        name: "open_app",
        pat: &[W(&["open", "launch"]), App],
        build: |c, _| {
            Some(Instant::Run(vec![Action::OpenApp {
                name: c.app.clone()?,
            }]))
        },
    },
];

/// The Tier 0 grammar.
#[derive(Clone, Debug, Default)]
pub struct Grammar {
    style: KeyStyle,
    /// Longest names first.
    apps: Option<Vec<AppName>>,
}

impl Grammar {
    pub fn new(style: KeyStyle) -> Self {
        Self { style, apps: None }
    }

    /// Only these apps open by name, and "open X" for anything else goes
    /// to the planner. Case is ignored; the action carries the app's own
    /// spelling.
    pub fn with_apps<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut apps: Vec<AppName> = names
            .into_iter()
            .filter_map(|n| {
                let name = n.as_ref().trim();
                let name = name.strip_suffix(".app").unwrap_or(name).trim();
                let words: Vec<String> = words(name).into_iter().map(|w| w.lower).collect();
                (!words.is_empty() && words.len() <= MAX_APP_WORDS).then(|| AppName {
                    words,
                    name: name.to_string(),
                })
            })
            .collect();
        apps.sort_by(|a, b| {
            b.words
                .len()
                .cmp(&a.words.len())
                .then_with(|| a.name.cmp(&b.name))
        });
        apps.dedup_by(|a, b| a.words == b.words);
        self.apps = Some(apps);
        self
    }

    pub fn style(&self) -> KeyStyle {
        self.style
    }

    /// The command `utterance` is, if it is one as a whole.
    pub fn parse(&self, utterance: &str) -> Option<InstantMatch> {
        let all = words(utterance);
        self.parse_words(utterance, strip_leading(&all))
    }

    /// Literal first ("type hello please" types all three words), then
    /// without trailing politeness ("scroll down please").
    fn parse_words(&self, raw: &str, w: &[Word]) -> Option<InstantMatch> {
        self.first_rule(raw, w).or_else(|| {
            let t = strip_trailing(w);
            (t.len() < w.len())
                .then(|| self.first_rule(raw, t))
                .flatten()
        })
    }

    fn cx(&self, mode: Mode) -> Cx<'_> {
        Cx {
            mode,
            style: self.style,
            apps: self.apps.as_deref(),
        }
    }

    fn first_rule(&self, raw: &str, w: &[Word]) -> Option<InstantMatch> {
        if w.is_empty() {
            return None;
        }
        let cx = self.cx(Mode::Whole);
        RULES.iter().find_map(|r| {
            let mut caps = Caps::default();
            if !matches(r.pat, w, &mut caps, &cx) {
                return None;
            }
            if let Some((a, b)) = caps.span {
                caps.text = Some(raw.get(a..b)?.to_string());
            }
            Some(InstantMatch {
                rule: r.name,
                command: (r.build)(&caps, self.style)?,
            })
        })
    }

    /// Where a streaming transcript stands; see [`Partial`].
    pub fn parse_partial(&self, partial: &str) -> Partial {
        let all = words(partial);
        let w = strip_leading(&all);
        if let Some(m) = self.parse_words(partial, w) {
            return Partial::Complete(m);
        }
        if w.is_empty() || LEADING.iter().any(|p| phrase_prefix(w, p)) {
            return Partial::Prefix;
        }
        let cx = self.cx(Mode::Prefix);
        if RULES
            .iter()
            .any(|r| matches(r.pat, w, &mut Caps::default(), &cx))
        {
            return Partial::Prefix;
        }
        // A command, then the start of "please" / "thank you".
        let polite_tail = TRAILING.iter().any(|p| {
            (1..=p.len().min(w.len() - 1)).any(|k| {
                phrase_prefix(&w[w.len() - k..], &p[..k])
                    && self.parse_words(partial, &w[..w.len() - k]).is_some()
            })
        });
        if polite_tail {
            Partial::Prefix
        } else {
            Partial::NoMatch
        }
    }

    /// `partial` is a whole command that no more words can change ("please"
    /// and "thanks" aside): "new tab" or "go back", unlike "scroll down"
    /// ("… a lot"), "search" ("… for") or "open Safari" ("… Technology
    /// Preview"). Only such a command may end the turn on a short pause
    /// ([`Pause::Quick`](deskmage_core::endpoint::Pause::Quick)).
    pub fn is_final(&self, partial: &str) -> bool {
        let all = words(partial);
        let w = strip_leading(&all);
        if self.parse_words(partial, w).is_none() {
            return false;
        }
        // One more word, whatever it is. An empty word is the start of
        // every word, and a prefix match takes it wherever a pattern could
        // go on.
        let mut more = w.to_vec();
        more.push(Word {
            lower: String::new(),
            text: String::new(),
            start: partial.len(),
            end: partial.len(),
        });
        let cx = self.cx(Mode::Prefix);
        !RULES
            .iter()
            .any(|r| matches(r.pat, &more, &mut Caps::default(), &cx))
    }
}

/// The actions `request` asks for, with their rule, if it is a whole command
/// that needs nothing of the window in front: to open an app or a page, or to
/// mute the sound. The others ("scroll down") are for the app that is worked
/// in, and a request that was typed somewhere else does not say which.
pub fn anywhere(request: &str) -> Option<(&'static str, Vec<Action>)> {
    let m = Grammar::new(KeyStyle::HERE).parse(request)?;
    let Instant::Run(actions) = m.command else {
        return None;
    };
    let needs_none = |a: &Action| {
        matches!(
            a,
            Action::OpenApp { .. } | Action::Navigate { .. } | Action::Mute { .. }
        )
    };
    actions.iter().all(needs_none).then_some((m.rule, actions))
}

/// What to do with one utterance (as JSON: tagged by `route`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "route", rename_all = "snake_case")]
pub enum Route {
    /// Run these actions now (Tier 0), through the engine.
    Run {
        rule: &'static str,
        actions: Vec<Action>,
    },
    Stop,
    Pause,
    Resume,
    /// Not an instant command: the planner takes it.
    Planner,
}

/// The grammar, plus the memory "again" needs.
#[derive(Clone, Debug, Default)]
pub struct Tier0 {
    grammar: Grammar,
    last: Option<Vec<Action>>,
}

impl Tier0 {
    pub fn new(grammar: Grammar) -> Self {
        Self {
            grammar,
            last: None,
        }
    }

    pub fn grammar(&self) -> &Grammar {
        &self.grammar
    }

    /// Record a batch that completed, from any tier, for "again".
    pub fn remember(&mut self, actions: &[Action]) {
        if !actions.is_empty() {
            self.last = Some(actions.to_vec());
        }
    }

    pub fn route(&self, utterance: &str) -> Route {
        let Some(m) = self.grammar.parse(utterance) else {
            return Route::Planner;
        };
        match m.command {
            Instant::Run(actions) => Route::Run {
                rule: m.rule,
                actions,
            },
            // Nothing to repeat: the planner works out what was meant.
            Instant::Again => match &self.last {
                Some(a) => Route::Run {
                    rule: m.rule,
                    actions: a.clone(),
                },
                None => Route::Planner,
            },
            Instant::Stop => Route::Stop,
            Instant::Pause => Route::Pause,
            Instant::Resume => Route::Resume,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::action::Target;
    use deskmage_core::keys::KeyParseError;
    use std::collections::BTreeSet;

    fn key_action(combo: &str) -> Action {
        Action::Key {
            combo: combo.parse().expect("valid combo"),
            target: None,
        }
    }

    fn run_with(g: &Grammar, s: &str) -> Vec<Action> {
        match g.parse(s) {
            Some(InstantMatch {
                command: Instant::Run(a),
                ..
            }) => a,
            other => panic!("{s:?}: {other:?}"),
        }
    }

    fn run(s: &str) -> Vec<Action> {
        run_with(&Grammar::default(), s)
    }

    /// The guide's list of commands is right, and has them all.
    #[test]
    fn the_guide_lists_every_command() {
        let guide = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/GUIDE.md");
        let guide = std::fs::read_to_string(guide).unwrap();
        let (_, after) = guide
            .split_once("\n## Commands that need no model\n")
            .unwrap();
        let (list, _) = after.split_once("\n## ").unwrap();
        let mut known = BTreeSet::new();
        for row in list.lines().filter(|l| l.starts_with("| ")) {
            let in_a_terminal = ["| Open", "| Sound"].iter().any(|r| row.starts_with(r));
            for command in row.split('"').skip(1).step_by(2) {
                let found = Grammar::default().parse(command);
                known.insert(found.unwrap_or_else(|| panic!("{command}")).rule);
                assert_eq!(anywhere(command).is_some(), in_a_terminal, "{command}");
            }
        }
        assert_eq!(known, RULES.iter().map(|r| r.name).collect());
        // docs/INTERNALS.md says how many.
        assert_eq!(known.len(), 36);
    }

    fn rule(s: &str) -> Option<&'static str> {
        Grammar::default().parse(s).map(|m| m.rule)
    }

    #[test]
    fn whole_commands_become_actions() {
        assert_eq!(run("undo"), [key_action("cmd+z")]);
        assert_eq!(run("Undo that."), [key_action("cmd+z")]);
        assert_eq!(run("next tab"), [key_action("ctrl+tab")]);
        assert_eq!(
            run("go to the previous tab"),
            [key_action("ctrl+shift+tab")]
        );
        assert_eq!(run("open a new tab"), [key_action("cmd+t")]);
        assert_eq!(run("open new tab"), [key_action("cmd+t")]);
        assert_eq!(run("close this tab"), [key_action("cmd+w")]);
        assert_eq!(
            run("reopen the last closed tab"),
            [key_action("cmd+shift+t")]
        );
        assert_eq!(run("go back"), [key_action("cmd+[")]);
        assert_eq!(run("refresh the page"), [key_action("cmd+r")]);
        assert_eq!(run("zoom in"), [key_action("cmd+=")]);
        assert_eq!(run("page down"), [key_action("pagedown")]);
        assert_eq!(run("scroll to the top"), [key_action("cmd+up")]);
        assert_eq!(run("select all"), [key_action("cmd+a")]);
        assert_eq!(run("find on this page"), [key_action("cmd+f")]);
        assert_eq!(run("press command shift t"), [key_action("cmd+shift+t")]);
        assert_eq!(run("press cmd+shift+t"), [key_action("cmd+shift+t")]);
        assert_eq!(run("hit enter"), [key_action("Return")]);
        assert_eq!(run("press the down arrow"), [key_action("down")]);
        assert_eq!(run("press page up"), [key_action("pageup")]);
        assert_eq!(run("press f5"), [key_action("f5")]);
    }

    #[test]
    fn scrolling_follows_the_dom_convention_and_understands_amounts() {
        let scroll = |s: &str| match run(s).as_slice() {
            [
                Action::Scroll {
                    dx,
                    dy,
                    target: None,
                },
            ] => (*dx, *dy),
            other => panic!("{other:?}"),
        };
        assert_eq!(scroll("scroll down"), (0, 300));
        assert_eq!(scroll("scroll up"), (0, -300));
        assert_eq!(scroll("scroll right a bit"), (100, 0));
        assert_eq!(scroll("scroll down a lot"), (0, 1200));
        assert_eq!(scroll("scroll way down"), (0, 1200));
        assert_eq!(scroll("please scroll down 3 times"), (0, 900));
        assert_eq!(scroll("scroll left two"), (-600, 0));
        assert_eq!(rule("scroll down 99 times"), None, "out of range: planner");
    }

    #[test]
    fn urls_apps_and_text_keep_their_spelling() {
        let nav = |url: &str| [Action::Navigate { url: url.into() }];
        assert_eq!(run("go to github.com"), nav("https://github.com"));
        assert_eq!(
            run("Open news.ycombinator.com."),
            nav("https://news.ycombinator.com")
        );
        assert_eq!(
            run("visit localhost:3000/admin"),
            nav("http://localhost:3000/admin")
        );
        assert_eq!(run("open 192.168.1.1"), nav("http://192.168.1.1"));
        assert_eq!(
            run("open https://example.com/A?b=1"),
            nav("https://example.com/A?b=1")
        );
        let open = |name: &str| [Action::OpenApp { name: name.into() }];
        assert_eq!(run("open Visual Studio Code"), open("Visual Studio Code"));
        assert_eq!(run("could you launch Safari please"), open("Safari"));
        assert_eq!(run("open Safari now thank you"), open("Safari"));
        for s in [
            "open Google Chrome and go to wikipedia.org",
            "Launch Google Chrome, then open wikipedia.org please.",
            "open Google Chrome and then visit wikipedia.org",
        ] {
            let both = [open("Google Chrome"), nav("https://wikipedia.org")];
            assert_eq!(run(s), both.concat(), "{s:?}");
        }
        let typed = |s: &str| match run(s).as_slice() {
            [
                Action::Type {
                    text,
                    clear_first: false,
                    target: None,
                },
            ] => text.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            typed("type Hello, world!  It's \"me\"."),
            "Hello, world!  It's \"me\"."
        );
        // What the file manager is called, where it is called so.
        let pc = Grammar::new(KeyStyle::Pc);
        for (s, name) in [
            ("open files", "files"),
            ("Please open Files.", "Files"),
            ("launch File Explorer", "File Explorer"),
            ("open file manager", "file manager"),
        ] {
            assert_eq!(run_with(&pc, s), open(name), "{s:?}");
            assert_eq!(rule(s), None, "{s:?} on a Mac");
        }
        let both = [open("files"), nav("https://example.com")].concat();
        assert_eq!(run_with(&pc, "open files and go to example.com"), both);
        for s in [
            "open my files",
            "open file",
            "open files from May",
            "open the file manager",
        ] {
            assert_eq!(pc.parse(s), None, "{s:?}");
        }
        // Dictation is literal: no politeness is taken off the text.
        assert_eq!(typed("type hello please"), "hello please");
        assert_eq!(typed("please type thank you"), "thank you");
    }

    #[test]
    fn an_app_catalog_canonicalizes_names_and_refuses_unknown_ones() {
        let g = Grammar::default().with_apps([
            "Safari",
            "Visual Studio Code",
            "The Unarchiver",
            "Notes.app",
            "Visual",
        ]);
        let open = |s: &str| match run_with(&g, s).as_slice() {
            [Action::OpenApp { name }] => name.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(open("open visual studio code"), "Visual Studio Code");
        assert_eq!(open("open Visual"), "Visual");
        assert_eq!(open("open the unarchiver"), "The Unarchiver");
        assert_eq!(open("launch notes"), "Notes");
        assert_eq!(g.parse("open settings"), None, "not installed: planner");
        assert_eq!(g.parse_partial("open visual stu"), Partial::Prefix);
        assert_eq!(g.parse_partial("open the unarch"), Partial::Prefix);
        assert_eq!(g.parse_partial("open the sett"), Partial::NoMatch);
        // Could still be a URL ("open sett.io").
        assert_eq!(g.parse_partial("open sett"), Partial::Prefix);
        assert!(matches!(
            g.parse("open github.com").map(|m| m.rule),
            Some("navigate")
        ));
    }

    #[test]
    fn anything_more_than_a_command_goes_to_the_planner() {
        for s in [
            "scroll down and open the second link",
            "open Chrome and go to wikipedia",
            "open Chrome and go to wikipedia.org and look up Oslo",
            "open Chrome and Slack",
            "undo the last three edits in the spreadsheet",
            "open my email",
            "open the door",
            "open new york times",
            "close all the tabs",
            "go to the settings and turn on dark mode",
            "find the cheapest flight to Oslo",
            "start recording",
            "what's the weather",
            "send it",
            "stop the music",
            "press the send button",
            "type",
            "mute the call",
            "turn off the lights",
            "turn on wifi",
            "",
            "please",
        ] {
            assert_eq!(rule(s), None, "{s:?}");
        }
    }

    #[test]
    fn mute_and_unmute_the_sound_output() {
        let mute = |m| vec![Action::Mute { muted: m }];
        for s in [
            "mute",
            "Mute.",
            "mute the sound",
            "mute audio",
            "mute my mac",
            "turn off the sound",
            "turn the volume off",
            "mute please",
        ] {
            assert_eq!(run(s), mute(true), "{s:?}");
        }
        for s in [
            "unmute",
            "unmute the sound",
            "turn on the sound",
            "turn sound on",
        ] {
            assert_eq!(run(s), mute(false), "{s:?}");
        }
        let g = Grammar::default();
        assert_eq!(g.parse_partial("turn"), Partial::Prefix);
        assert_eq!(g.parse_partial("turn off the"), Partial::Prefix);
        assert_eq!(g.parse_partial("turn off the lights"), Partial::NoMatch);
        // Whole only: "mute" may still grow into "mute the sound".
        assert!(matches!(g.parse_partial("mute"), Partial::Complete(_)));
    }

    #[test]
    fn controls_and_pc_shortcuts() {
        let g = Grammar::default();
        for (s, want) in [
            ("stop", Instant::Stop),
            ("cancel that", Instant::Stop),
            ("never mind", Instant::Stop),
            ("pause", Instant::Pause),
            ("hold on", Instant::Pause),
            ("keep going", Instant::Resume),
            ("do it again", Instant::Again),
            ("one more time", Instant::Again),
        ] {
            assert_eq!(g.parse(s).map(|m| m.command), Some(want), "{s:?}");
        }
        let pc = Grammar::new(KeyStyle::Pc);
        assert_eq!(run_with(&pc, "undo"), [key_action("ctrl+z")]);
        assert_eq!(run_with(&pc, "redo"), [key_action("ctrl+y")]);
        assert_eq!(run_with(&pc, "go back"), [key_action("alt+left")]);
        assert_eq!(
            run_with(&pc, "scroll to the bottom"),
            [key_action("ctrl+end")]
        );
    }

    /// Every rule is reachable, in both key styles: a combo that failed to
    /// parse would make its rule silently dead.
    #[test]
    fn every_rule_is_reachable_in_both_styles() {
        let samples = [
            "stop",
            "never mind",
            "nevermind",
            "pause",
            "resume",
            "keep going",
            "again",
            "repeat",
            "one more time",
            "mute",
            "unmute",
            "undo",
            "redo",
            "copy",
            "cut",
            "paste",
            "select all",
            "save",
            "new tab",
            "new window",
            "close tab",
            "reopen tab",
            "next tab",
            "previous tab",
            "back",
            "forward",
            "reload",
            "zoom in",
            "zoom out",
            "reset zoom",
            "actual size",
            "page down",
            "page up",
            "scroll to the top",
            "scroll to the bottom",
            "scroll way down",
            "scroll down",
            "find",
            "type hi",
            "press tab",
            "go to example.com",
            "open Safari",
            "open Safari and go to example.com",
        ];
        let all: BTreeSet<&str> = RULES.iter().map(|r| r.name).collect();
        for style in [KeyStyle::Mac, KeyStyle::Pc] {
            let g = Grammar::new(style);
            let hit: BTreeSet<&str> = samples
                .iter()
                .map(|s| g.parse(s).unwrap_or_else(|| panic!("{style:?} {s:?}")).rule)
                .collect();
            assert_eq!(hit, all, "{style:?}");
        }
    }

    #[test]
    fn key_words_are_keys() {
        for w in KEY_WORDS {
            if ["page", "arrow", "key"].contains(w) {
                continue;
            }
            let ok = match w.parse::<KeyCombo>() {
                Ok(_) | Err(KeyParseError::OnlyModifiers(_)) => true,
                Err(_) => false,
            };
            assert!(ok, "{w:?}");
        }
    }

    #[test]
    fn only_a_command_no_more_words_can_change_is_final() {
        let g = Grammar::new(KeyStyle::Mac);
        for s in [
            "new tab",
            "open a new window",
            "go back",
            "close the tab",
            "select all",
            "zoom in",
            "page down",
            "scroll down 3 times",
            "scroll way down",
            "undo it",
            "open github.com",
            "new tab please",
            "could you close this tab",
            "do it again",
            "stop everything",
            "never mind",
            "reload the page",
            "go to the top",
        ] {
            assert!(g.is_final(s), "{s:?}");
        }
        for s in [
            "scroll down",   // … a lot
            "scroll down 3", // … times
            "undo",          // … it
            "search",        // … for
            "type hello",    // … world
            "open safari",   // … technology preview
            "press return",  // … key
            "stop",          // … it
            "reload",        // … the page
            "new",
            "go to the",
            "click new note",
            "",
        ] {
            assert!(!g.is_final(s), "{s:?}");
        }
        // Nor is an app that no longer name goes on from: "… and go to
        // github.com".
        let g = Grammar::new(KeyStyle::Mac).with_apps(["Safari", "Notes"]);
        assert!(!g.is_final("open notes"));
        assert!(g.is_final("open notes and go to github.com"));
    }

    #[test]
    fn partial_transcripts_say_whether_to_wait() {
        let g = Grammar::default();
        for s in [
            "",
            "could",
            "could you",
            "scr",
            "scroll",
            "scroll do",
            "next",
            "go to",
            "type",
            "press command",
            "scroll down pl",
        ] {
            assert_eq!(g.parse_partial(s), Partial::Prefix, "{s:?}");
        }
        for s in ["scroll down", "undo", "next tab", "open Safari"] {
            assert!(matches!(g.parse_partial(s), Partial::Complete(_)), "{s:?}");
        }
        for s in [
            "what's the",
            "book a",
            "send the email",
            "scroll down and",
            "press the send",
        ] {
            assert_eq!(g.parse_partial(s), Partial::NoMatch, "{s:?}");
        }
    }

    /// Monotone: every prefix of a command, cut anywhere (mid-word too),
    /// is Prefix or Complete, never NoMatch.
    #[test]
    fn no_prefix_of_a_command_is_handed_to_the_planner() {
        let apps = Grammar::default().with_apps(["Visual Studio Code", "Safari"]);
        let corpus = [
            "could you scroll down a lot please",
            "please go to github.com",
            "go to localhost:3000/admin",
            "hit enter",
            "press command shift t",
            "press the down arrow",
            "open Visual Studio Code",
            "type Hello, world!",
            "reopen the last closed tab",
            "scroll left 3 times",
            "scroll right two",
            "scroll way down",
            "scroll up a tiny bit",
            "do it again",
            "never mind",
            "one more time",
            "switch to the next tab",
            "go to the previous tab",
            "zoom in",
            "select all",
            "scroll to the bottom",
            "search this page",
            "open a new window",
            "keep going",
            "hold on",
            "undo that thank you",
            "ok so close the tab for me",
            "open Safari and then go to example.com please",
        ];
        let pc = Grammar::new(KeyStyle::Pc);
        let files = ["open files", "open file explorer and go to example.com"];
        let named = [
            (&Grammar::default(), corpus.as_slice()),
            (&apps, &corpus),
            (&pc, &corpus),
            (&pc, &files),
        ];
        for (g, corpus) in named {
            for s in corpus {
                assert!(matches!(g.parse_partial(s), Partial::Complete(_)), "{s:?}");
                for (i, _) in s.char_indices().skip(1) {
                    let cut = &s[..i];
                    assert_ne!(g.parse_partial(cut), Partial::NoMatch, "{cut:?} of {s:?}");
                }
            }
        }
    }

    #[test]
    fn what_needs_no_window_can_be_asked_for_anywhere() {
        let rule = |s: &str| anywhere(s).map(|(rule, _)| rule);
        assert_eq!(rule("open Firefox"), Some("open_app"));
        assert_eq!(rule("please go to github.com"), Some("navigate"));
        assert_eq!(rule("mute"), Some("mute"));
        let (rule_of_both, actions) = anywhere("open Firefox and go to github.com").unwrap();
        assert_eq!((rule_of_both, actions.len()), ("open_app_and_page", 2));
        // Which app is to scroll, and what is to be typed where?
        for s in [
            "scroll down",
            "new tab",
            "copy that",
            "type hello",
            "press enter",
        ] {
            assert!(Grammar::default().parse(s).is_some(), "{s:?}");
            assert_eq!(rule(s), None, "{s:?}");
        }
        // Nothing runs that could be stopped, paused or done again.
        for s in ["stop", "pause", "resume", "do it again", "open my email"] {
            assert_eq!(rule(s), None, "{s:?}");
        }
    }

    #[test]
    fn again_repeats_the_last_completed_batch_or_defers_to_the_planner() {
        let mut t = Tier0::default();
        assert_eq!(t.route("again"), Route::Planner, "nothing to repeat yet");
        let Route::Run { actions, .. } = t.route("scroll down a lot") else {
            panic!()
        };
        assert_eq!(t.route("again"), Route::Planner, "it has not run yet");
        t.remember(&actions);
        assert_eq!(
            t.route("do it again"),
            Route::Run {
                rule: "again",
                actions
            }
        );
        let planned = vec![Action::Press {
            target: Target::label("Export"),
        }];
        t.remember(&planned);
        assert_eq!(
            t.route("repeat"),
            Route::Run {
                rule: "again",
                actions: planned
            }
        );
        assert_eq!(t.route("stop"), Route::Stop);
        assert_eq!(t.route("book a flight to Oslo"), Route::Planner);
    }

    #[test]
    fn matching_takes_microseconds() {
        let g = Grammar::default();
        let inputs = [
            "scroll down a lot",
            "go to github.com",
            "book a flight to Oslo next Tuesday and email me the receipt",
            "open Visual Studio Code",
            "type the quick brown fox jumps over the lazy dog",
        ];
        let t = std::time::Instant::now();
        let mut n = 0;
        for _ in 0..200 {
            for s in inputs {
                n += usize::from(g.parse(s).is_some());
            }
        }
        let per = t.elapsed() / 1000;
        assert_eq!(n, 800);
        // Debug build, any machine: far inside Tier 0's 15 ms budget.
        assert!(
            per < std::time::Duration::from_millis(1),
            "{per:?} per utterance"
        );
    }
}
