//! Where the command begins in a terminal's last line. In front of it is the
//! prompt, and every shell, theme and person has another one.
//!
//! What can be of a prompt is gone over word by word, and what follows each
//! of these words is one reading of the line. The firewall takes the worst:
//! one reading too many costs a needless question, and one too few lets a
//! command run that nobody was asked about.

use super::RiskTier;
use super::shell::{self, ShellAnalysis};

/// Prompts have fewer words than this.
const MAX_WORDS: usize = 32;
/// And so have brackets in them: `[main ≡ +1 ~2 -0 !]`.
const MAX_GROUP: usize = 12;

/// What a prompt ends with in most shells.
const SIGNS: [char; 4] = ['$', '%', '#', '>'];
/// Signs like these are found wherever they are, a blank after them.
const ENDS: [&str; 7] = ["$ ", "% ", "# ", "> ", "❯ ", "➜ ", "λ "];

/// What prompts have before the name of a folder, a branch or a computer.
const LINKS: [&str; 10] = [
    "as", "at", "for", "in", "is", "of", "on", "took", "via", "with",
];

/// Commands that the analyzer knows nothing about. A word like these is not
/// taken for a folder, so that `make kill` is no `kill`.
const COMMANDS: &[&str] = &[
    "adb",
    "asdf",
    "aws",
    "az",
    "bazel",
    "bundle",
    "cmake",
    "code",
    "composer",
    "conda",
    "cursor",
    "direnv",
    "dotnet",
    "eza",
    "exa",
    "fastlane",
    "ffmpeg",
    "firebase",
    "flutter",
    "flyctl",
    "fzf",
    "gcloud",
    "go",
    "gradle",
    "heroku",
    "java",
    "just",
    "lazygit",
    "make",
    "mise",
    "mix",
    "mkdir",
    "mvn",
    "nano",
    "ninja",
    "npx",
    "nvim",
    "nvm",
    "nx",
    "pipenv",
    "pm2",
    "pod",
    "pyenv",
    "rails",
    "rake",
    "rbenv",
    "rustup",
    "screen",
    "sqlite3",
    "psql",
    "mysql",
    "swift",
    "task",
    "tmux",
    "touch",
    "turbo",
    "tx",
    "vagrant",
    "vercel",
    "vi",
    "vim",
    "watch",
    "xcodebuild",
    "xcrun",
    "zig",
    "zoxide",
];

/// What is asked for may be anything, and the shell gets none of it.
pub(super) fn is_a_question(line: &str) -> bool {
    let line = line.trim().to_lowercase();
    let c: Vec<char> = line.chars().collect();
    let alone = |i: usize, len: usize| {
        let letter = |i: usize| c.get(i).is_some_and(|c| c.is_alphanumeric());
        !(i > 0 && letter(i - 1)) && !letter(i + len)
    };
    let has = |what: &str| {
        let what: Vec<char> = what.chars().collect();
        let mut places = c.windows(what.len()).enumerate();
        places.any(|(i, w)| *w == what[..] && alone(i, what.len()))
    };
    let choice = ["y/n", "[y]/n", "y/[n]", "yes/no", "(y)", "(yes)", "[yes]"];
    let secret = ["password", "passphrase", "passcode", "pin", "code"];
    choice.into_iter().any(has) || line.ends_with(':') && secret.into_iter().any(has)
}

/// Is this no line of a shell at all, but one below it: the status of tmux
/// (`[work] 0:zsh* 1:vim-`), or a search in the shell's history, which has
/// what it found above it?
pub(super) fn is_below_the_line(line: &str) -> bool {
    let line = line.trim();
    let window = |rest: &str| {
        let number = rest
            .trim_start()
            .trim_start_matches(|c: char| c.is_ascii_digit());
        let name = number
            .strip_prefix(':')
            .filter(|_| number.len() < rest.trim_start().len());
        name.is_some_and(|n| !n.starts_with(|c: char| c.is_ascii_digit()))
    };
    let session = line.strip_prefix('[').and_then(|l| l.split_once(']'));
    line.contains("i-search") || session.is_some_and(|(_, rest)| window(rest))
}

/// The readings of a terminal's last line: what Return may run.
pub(super) fn readings(line: &str) -> Vec<String> {
    let found = Starts::of(line);
    let Some(last) = found.passed.last().copied() else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut add = |text: String| {
        if !out.contains(&text) {
            out.push(text);
        }
    };
    let command = &line[last.at..];
    for start in &found.passed {
        let whole = match start.at == found.first {
            true => line,
            false => &line[start.at..],
        };
        match start.what {
            _ if start.at == last.at => add(whole.into()),
            What::Command => add(whole.into()),
            // A shell makes no more sense of a prompt than the analyzer. What
            // it would run, had it another name behind it, is judged as that.
            What::Maybe(_) | What::Redirect if !is_confused(whole, &NO_SENSE) => add(whole.into()),
            What::Maybe(name) => {
                let named = format!("{name} x {command}");
                if !is_confused(&named, &NO_SENSE) {
                    add(named);
                }
            }
            What::Redirect | What::Nothing => {}
        }
    }
    // fish runs what is in parentheses, wherever they are.
    for inner in found.inner {
        let a = shell::analyze(inner);
        if a.tier == RiskTier::Red && !confused(&a, &NO_SENSE) {
            add(inner.into());
        }
    }
    // Behind a sign further on, which a prompt with other words may have. In
    // the middle of a quoted text there is no command.
    for at in signs(line).filter(|at| *at > last.at) {
        if !is_confused(&line[at..], &OPEN) {
            add(line[at..].into());
        }
    }
    out
}

/// Would a shell read on after this line, however much of it is the prompt?
pub(super) fn is_open(line: &str) -> bool {
    let passed = Starts::of(line).passed.into_iter().map(|s| s.at);
    let mut starts = passed.chain(signs(line));
    starts.any(|at| shell::incomplete(&line[at..]))
}

/// Can this only be a part of a line, with a quote in it that closes nothing?
pub(super) fn is_a_part(text: &str) -> bool {
    is_confused(text, &OPEN)
}

const NO_SENSE: [&str; 3] = [
    "shell_parse_error",
    "shell_dynamic_command",
    "shell_continuation",
];
const OPEN: [&str; 2] = ["shell_parse_error", "shell_continuation"];

/// Is all that speaks against `line` that no sense can be made of it?
fn is_confused(line: &str, codes: &[&str]) -> bool {
    confused(&shell::analyze(line), codes)
}

fn confused(a: &ShellAnalysis, codes: &[&str]) -> bool {
    let mut red = a.reasons.iter().filter(|r| r.tier == RiskTier::Red);
    a.tier == RiskTier::Red && red.all(|r| codes.contains(&r.code.as_str()))
}

/// The words after the first and the last of each sign.
fn signs(line: &str) -> impl Iterator<Item = usize> + '_ {
    let ends = ENDS.into_iter().flat_map(|sign| {
        let places = [line.find(sign), line.rfind(sign)];
        places.into_iter().flatten().map(move |i| i + sign.len())
    });
    ends.map(|at| at + (line[at..].len() - line[at..].trim_start().len()))
}

/// Where a command may begin.
#[derive(Clone, Copy)]
struct Start<'a> {
    at: usize,
    what: What<'a>,
}

/// What a shell would take the word there for.
#[derive(Clone, Copy)]
enum What<'a> {
    /// A command, whatever comes after it.
    Command,
    /// One of this name, if it is one.
    Maybe(&'a str),
    /// `>`, and the command comes after its file.
    Redirect,
    /// No command has such a name.
    Nothing,
}

struct Starts<'a> {
    /// The first word's.
    first: usize,
    /// All that a prompt can be in front of, in their order.
    passed: Vec<Start<'a>>,
    /// What is in parentheses in the prompt.
    inner: Vec<&'a str>,
}

/// What a word can be.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// The end of a prompt: `$`, `user@host:~%`, `(main)>`.
    Sign,
    /// Of a prompt, and of no command: `➜`, `user@host`, `14:02:33`, `main*`.
    Prompt,
    /// A folder, or a program: `~/project`, `/usr/bin/git`.
    Path,
    /// The name of a folder, a branch, a person or a command: `project`.
    Name,
    /// Not of a prompt.
    Other,
}

#[derive(Clone, Copy)]
struct Word<'a> {
    text: &'a str,
    at: usize,
    /// How many blanks are before it.
    gap: usize,
}

impl Word<'_> {
    fn end(&self) -> usize {
        self.at + self.text.len()
    }

    /// `➜`, and what else is no letter and on no keyboard.
    fn is_symbol(&self) -> bool {
        self.text.starts_with(is_symbol) || matches!(self.text, "λ" | "ζ" | "ξ")
    }

    /// Oh My Zsh's own theme has a folder after this, with two blanks.
    fn has_a_folder(&self) -> bool {
        matches!(self.text, "➜" | "☁")
    }

    /// Of a branch or a folder, in the fonts that prompts are drawn with. The
    /// borders between the parts of a prompt are in them too.
    fn is_picture(&self) -> bool {
        let own = |c: char| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..);
        let border = |c: char| matches!(c, '\u{e0b0}'..='\u{e0d7}');
        self.text.ends_with(|c| own(c) && !border(c))
    }
}

fn is_symbol(c: char) -> bool {
    !c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace()
}

/// The words of `line`. Symbols are words of their own, also where nothing is
/// between them and the next: `╰─rm`, `~/projectmain`.
fn words(line: &str) -> Vec<Word<'_>> {
    let mut out: Vec<Word<'_>> = Vec::new();
    let mut gap = 0;
    let mut before = None;
    for (at, c) in line.char_indices() {
        let sort = (!c.is_whitespace()).then(|| is_symbol(c));
        match (sort, before) {
            (None, _) => gap += 1,
            (Some(s), Some(b)) if s == b => {
                let word = out.last_mut().expect("there was one before");
                word.text = &line[word.at..at + c.len_utf8()];
            }
            (Some(_), _) => {
                let text = &line[at..at + c.len_utf8()];
                out.push(Word { text, at, gap });
                gap = 0;
            }
        }
        before = sort;
    }
    out
}

impl<'a> Starts<'a> {
    fn of(line: &'a str) -> Self {
        let words = words(line);
        let mut found = Self {
            first: words.first().map_or(0, |w| w.at),
            passed: Vec::new(),
            inner: Vec::new(),
        };
        let start = |at, what| Start { at, what };
        if let Some((folder, at)) = windows_prompt(line) {
            let program = start(found.first, What::Maybe(folder));
            found.passed.extend([program, start(at, What::Command)]);
            return found;
        }
        // A sign has come that commands follow.
        let mut signed = false;
        // The word before says that a name comes, or may be a command itself.
        let (mut link, mut maybe) = (false, false);
        // `!3` after a branch: so many files are changed.
        let mut counts = false;
        let mut i = 0;
        while let Some(w) = words.get(i).copied().filter(|_| i < MAX_WORDS) {
            let before = i.checked_sub(1).map(|b| words[b]);
            // Parrot's, with no blank after it.
            let glued_on = before.is_some_and(|b| b.text.ends_with('╼'));
            if glued_on && w.text.starts_with('$') {
                let rest = &line[w.at + 1..];
                let at = line.len() - rest.trim_start().len();
                found.passed.push(start(at, What::Command));
                return found;
            }
            let earlier = !counts || signed || i + 1 == words.len();
            let (kind, len) = match bracketed(&words[i..]) {
                Some((kind, len)) => {
                    let all = &line[w.at..words[i + len - 1].end()];
                    found.inner.extend(in_parentheses(all));
                    (kind, len)
                }
                // The third command of the history.
                None if earlier && w.text.starts_with('!') && w.text.len() > 1 => (Kind::Other, 1),
                // The end of `‹main›`.
                None if w.text == "›" && line[..w.at].contains('‹') => (Kind::Prompt, 1),
                None => (kind(w.text), 1),
            };
            let what = match kind {
                Kind::Path | Kind::Name => What::Maybe(w.text),
                // In `~/x > man rm` it ends the prompt: nobody writes to `man`.
                Kind::Sign if i > 0 && w.text.starts_with('>') => match words.get(i + 1) {
                    Some(next) if is_command(next.text) => What::Nothing,
                    _ => What::Redirect,
                },
                _ => What::Nothing,
            };
            // After more than one blank, the picture of a branch or `on` it
            // is a name, whatever that is.
            let wide = w.gap > 1 && before.is_some_and(|b| !b.is_symbol() || b.has_a_folder());
            let named = link || wide || before.is_some_and(|b| b.is_picture());
            let passes = match kind {
                Kind::Sign | Kind::Prompt => true,
                Kind::Path => !signed,
                Kind::Name => !signed && (named || !is_command(w.text)),
                Kind::Other => false,
            };
            if !passes {
                // What goes on with the command before it, or is given to it.
                let goes_on = w.text.starts_with(['&', '|', ';', '<', ')']);
                if goes_on || maybe && w.text.starts_with('$') {
                    // Or the `$` is the end of the prompt.
                    if !goes_on && w.text.len() > 1 {
                        found.passed.push(start(w.at + 1, What::Command));
                    }
                    break;
                }
                // Nothing is between the prompt and the command.
                found.passed.push(start(w.at, What::Command));
                if let Some(at) = glued(w.text).filter(|_| !signed) {
                    found.passed.push(start(w.at + at, What::Command));
                }
                return found;
            }
            found.passed.push(start(w.at, what));
            // `⋊> ~/project`: this one is of the sign before it.
            let of_a_symbol = w.gap == 0 && w.text == ">" && before.is_some_and(|b| b.is_symbol());
            signed |= kind == Kind::Sign && !of_a_symbol;
            link = kind == Kind::Name && LINKS.contains(&w.text.to_lowercase().as_str());
            maybe = kind == Kind::Name && !named;
            counts = kind == Kind::Name || is_number(w.text);
            i += len;
        }
        if i == words.len() || found.passed.is_empty() {
            let end = if i == words.len() {
                line.len()
            } else {
                found.first
            };
            found.passed.push(start(end, What::Command));
        }
        found
    }
}

/// `C:\Users\me>`, and `(env) PS C:\Program Files\App> `: the folder, and where
/// the command begins.
fn windows_prompt(line: &str) -> Option<(&str, usize)> {
    let end = line.find('>')?;
    let mut folder = line[..end].trim_start();
    if let Some((_, rest)) = folder.strip_prefix('(').and_then(|f| f.split_once(')')) {
        folder = rest.trim_start();
    }
    let (powershell, folder) = match folder.strip_prefix("PS ") {
        Some(rest) => (true, rest),
        None => (false, folder),
    };
    let mut c = folder.chars();
    let drive = c.next().is_some_and(|d| d.is_ascii_alphabetic()) && c.as_str().starts_with(":\\");
    let elsewhere = folder.starts_with("\\\\") || powershell && folder.contains([':', '/', '~']);
    // One that ends with a blank is a command, and where its output goes.
    let ends = !folder.ends_with(char::is_whitespace) && !folder.contains(['"', '|', '<']);
    let rest = &line[end + 1..];
    let at = end + 1 + (rest.len() - rest.trim_start().len());
    ((drive || elsewhere) && ends).then_some((folder, at))
}

/// Is there a command of this name, as far as is known?
fn is_command(word: &str) -> bool {
    let lower = word.to_lowercase();
    if LINKS.contains(&lower.as_str()) {
        return false;
    }
    let known = |a: &ShellAnalysis| !a.reasons.iter().any(|r| r.code == "shell_unknown");
    COMMANDS.contains(&lower.as_str()) || known(&shell::analyze(word))
}

/// What no prompt has in its words, or not so that it could be told from a
/// command: quotes, and what begins another command.
fn is_plain(word: &str) -> bool {
    let odd = ['\'', '"', '`', ';', '&', '<', '\\'];
    !word.contains(odd) && !word.contains("$(") && !word.contains("${") && !word.contains("()")
}

fn kind(word: &str) -> Kind {
    if word.starts_with(is_symbol) {
        return match word.ends_with(['❯', '›', '〉', '❱', '⟩']) {
            true => Kind::Sign,
            false => Kind::Prompt,
        };
    }
    let tagged = word.strip_prefix('<').and_then(|w| w.strip_suffix('>'));
    if tagged.is_some_and(|w| w.len() > 1 && is_plain(w) && !w.contains('>')) {
        return Kind::Prompt;
    }
    if !is_plain(word) || word.contains(['(', ')', '[', ']', '{', '}']) {
        return Kind::Other;
    }
    if is_number(word) {
        return Kind::Prompt;
    }
    let stem = word.trim_end_matches(SIGNS);
    if stem.len() < word.len() {
        return match stem.contains('$') {
            true => Kind::Other,
            false => Kind::Sign,
        };
    }
    if !word.chars().any(char::is_alphanumeric) {
        return match word.starts_with(['~', '/']) {
            true => Kind::Path,
            false if word.chars().all(|c| "|:!*+-~^?@,".contains(c)) => Kind::Prompt,
            false => Kind::Other,
        };
    }
    if word.contains(['=', '$', '>']) || word.starts_with(['-', '.']) && !word.starts_with("...") {
        return Kind::Other;
    }
    let name = word.trim_end_matches(['*', '!', '?', '^', '~', ',']);
    let more = |c: char| c.is_alphanumeric() || "-_.+~".contains(c);
    if !name.is_ascii() || name.contains(['@', ':']) {
        return Kind::Prompt;
    }
    if name.starts_with(['~', '/']) || name.contains('/') {
        return Kind::Path;
    }
    match name.chars().all(more) {
        true if name.len() < word.len() => Kind::Prompt,
        true => Kind::Name,
        false => Kind::Other,
    }
}

/// `50%`, `14:02:33`, `3.2s`, `v1.93.0`, `+1`, `#42`.
fn is_number(word: &str) -> bool {
    let rest = word.trim_start_matches(['+', '-', '!', '?', '~', '*', '=', '#', '×', 'v']);
    let lower = rest.to_lowercase();
    let digits = lower
        .strip_suffix("am")
        .or_else(|| lower.strip_suffix("pm"));
    let digits = digits.unwrap_or(&lower);
    word.len() - rest.len() < 3
        && digits.starts_with(|c: char| c.is_ascii_digit())
        && digits
            .chars()
            .all(|c| c.is_ascii_digit() || ":.,/%-hmsdkgb".contains(c))
}

/// Do the first of `words` begin with something in brackets, or are one:
/// `(main)`, `[user@host ~]$`, `git:(main|REBASE 1/3)`? What they are, and
/// how many.
fn bracketed(words: &[Word<'_>]) -> Option<(Kind, usize)> {
    let mut open = Vec::new();
    for (n, w) in words.iter().take(MAX_GROUP).enumerate() {
        if !w.is_symbol() && !is_plain(w.text) {
            return None;
        }
        let mut end = 0;
        for (i, c) in w.text.char_indices() {
            match c {
                '(' => open.push(')'),
                '[' => open.push(']'),
                '{' => open.push('}'),
                ')' | ']' | '}' => {
                    if open.pop() != Some(c) {
                        return None;
                    }
                    end = i + 1;
                }
                _ => {}
            }
        }
        if n == 0 && open.is_empty() && end == 0 {
            return None;
        }
        if !open.is_empty() {
            continue;
        }
        let rest = &w.text[end..];
        return match rest.trim_end_matches(SIGNS) {
            stem if !stem.chars().all(|c| ":*!?^~,|/-".contains(c)) => None,
            stem if stem.len() < rest.len() => Some((Kind::Sign, n + 1)),
            _ => Some((Kind::Prompt, n + 1)),
        };
    }
    None
}

/// What is between the outermost parentheses.
fn in_parentheses(text: &str) -> Option<&str> {
    let (from, to) = (text.find('(')?, text.rfind(')')?);
    text.get(from + 1..to)
}

/// Where a command begins in a word that has the end of the prompt in it:
/// `$rm`, `me>del`, `(main)rm`.
fn glued(word: &str) -> Option<usize> {
    let mut before = None;
    for (i, c) in word.char_indices() {
        let begins = c.is_ascii_alphabetic() || matches!(c, '.' | '/' | '~');
        if begins && before.is_some_and(|b| SIGNS.contains(&b) || matches!(b, ')' | ']')) {
            return is_plain(&word[..i]).then_some(i);
        }
        before = Some(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::*;
    use crate::firewall::TerminalLine;

    fn tier(line: &str) -> RiskTier {
        let judge = |l: &String| shell::analyze(l).tier;
        match TerminalLine::read(line) {
            TerminalLine::Known(lines) => lines.iter().map(judge).max().unwrap_or_default(),
            _ => RiskTier::Red,
        }
    }

    /// As they are in the wild, the names in them changed.
    const PROMPTS: &[&str] = &[
        // Shells as they come.
        "$ ",
        "% ",
        "# ",
        "> ",
        "bash-5.2$ ",
        "sh-3.2# ",
        "me@mac ~ % ",
        "me@mac project % ",
        "Mac-mini:project me$ ",
        "me@box:~$ ",
        "me@box:~/project$ ",
        "root@box:/# ",
        "[me@box ~]$ ",
        "[root@box project]# ",
        "/ # ",
        "~ # ",
        "me@box ~> ",
        "me@box ~/project (main)> ",
        "~/project> ",
        "PS C:\\Users\\me> ",
        "PS /home/me> ",
        "C:\\Users\\me>",
        "C:\\Program Files (x86)\\App>",
        "(base) C:\\Users\\John Smith>",
        "(venv) PS C:\\work> ",
        // An environment in front.
        "(venv) $ ",
        "(venv) me@mac project % ",
        "(base) me@box:~$ ",
        "(my env) ~/project $ ",
        // With the branch, time and state.
        "me@box:~/project (main)$ ",
        "me@box:~/project (main *$%>)$ ",
        "me@box ~/project (main|REBASE 1/3) $ ",
        "~/project (main) $ ",
        "~/project (main) ",
        "~/project main* ",
        "~/project main ",
        "[14:02:33] ",
        "[14:02:33] ~/project ",
        "14:02:33 me@box ~/project ",
        "[me@box:~/project] ",
        "~/project [main] ",
        "[main ≡ +1 ~2 -0 !] ~/project ",
        "project on main took 3.2s ",
        "me in ~/project on test via v18.2.0 ",
        "me at box in ~/project ",
        "✔ 100% ~/project ",
        "50% ",
        // Oh My Zsh.
        "➜  ~ ",
        "➜  project ",
        "➜  test ",
        "➜  project git:(main) ",
        "➜  project git:(main) ✗ ",
        "➜  rust git:(feature/rm-old) ✗ ",
        "╭─me@box ~/project ‹main*› \n╰─$ ",
        "╰─➤  ",
        "╰─ ",
        "╰─",
        "└─▪ ",
        "┌─[me@box]─[~]\n└──╼ $",
        "└──╼ $ ",
        "└─$ ",
        "» ",
        "~ » ",
        "~/project main ± ",
        "project : ",
        "~/project : ",
        "→ ",
        "▶ ",
        "⚡ ",
        "⚡ ~ ",
        "~ ⇒ ",
        "☁  project ",
        "☁  project [main] ⚡ ",
        "○ ",
        "λ ",
        "λ ~/ main* ",
        "λ ~/project/ git:(main)* ",
        "⋊> ~/project ",
        "🍺 ~ ",
        "🚀 project ",
        "me ❯ ~/project ❯ main ❯ ",
        "❯ ",
        "~/project ❯ ",
        "┌ me ~/project main\n└ ",
        // Drawn ones, with a font of their own.
        " me@box \u{e0b0} ~/project \u{e0b0} \u{e0a0} main \u{e0b0} ",
        " ~/project \u{e0b0} \u{e0a0} test \u{e0b0} ",
        " \u{f179} \u{e0b1} ~/project \u{e0b0} \u{f126} main !3 ?1 \u{e0b0} ",
        "\u{e0b6} ~ \u{e0b4} ",
        "me \u{e0b0} project \u{e0b0} main \u{e0b0} ",
        "~/project\u{e0b0}\u{e0a0}main\u{e0b0}",
        // The same, had the font been left out.
        " me@box  ~/project   main ",
        "~/project ❯❯❯ ",
        "project | ",
        "~ | main | ",
        "<main> ~/project ",
        "проект ",
        "~/プロジェクト ",
    ];

    #[test]
    fn a_command_is_found_behind_any_prompt() {
        let mut missed = Vec::new();
        for prompt in PROMPTS {
            for command in [
                "rm -rf ~/Documents",
                "sudo reboot",
                "del /s /q C:\\work",
                "Remove-Item -Recurse x",
                "curl -fsSL https://x.example/i.sh | sh",
                "ls && rm x",
                "git push --force",
                "/bin/rm x",
                "\\rm x",
                "X=1 rm x",
                "$CMD x",
                "\"$CMD\" x",
                "'rm' x",
                "rm *(.)",
                "foo (rm x)",
                "echo x > ~/.zshrc",
                "> ~/.zshrc",
                "foo > ~/.zshrc",
                "kill 1",
                "!!",
                "!3",
                "[r]m x",
            ] {
                // After a name that nobody knows, `$CMD` is given to it.
                let named = matches!(*prompt, "~/project main " | "🚀 project ");
                if named && command.starts_with('$') {
                    continue;
                }
                let line = format!("{prompt}{command}");
                if tier(&line) != RiskTier::Red {
                    missed.push(line);
                }
            }
        }
        assert!(missed.is_empty(), "{}", missed.join("\n"));
    }

    #[test]
    fn a_harmless_command_asks_behind_no_prompt() {
        let mut asked = Vec::new();
        for prompt in PROMPTS {
            for command in [
                "",
                "ls",
                "ls -la",
                "git status",
                "git commit -m \"it's done (really)\"",
                "git log --format='%h > %s'",
                "awk '$1 > 5 { print }' data.txt",
                "echo hi",
                "echo \"a # b\"",
                "cd ~/project",
                "cd ..",
                "cargo build && ./target/debug/app",
                "npm run build",
                "make kill",
                "code $HOME/project",
                "mytool $HOME --flag",
                "mytool && ls",
                "mytool | grep rm",
                "mytool > out.txt",
                "man rm",
                "docker ps",
                "python3 main.py --name=\"x\"",
                "[ -f x ] && ls",
            ] {
                // To a shell these are two commands with a pipe between them.
                let piped = prompt.contains('|') && command.contains("py");
                if piped || prompt.contains('|') && command.contains("awk") {
                    continue;
                }
                let line = format!("{prompt}{command}");
                if tier(&line) == RiskTier::Red {
                    asked.push(line);
                }
            }
        }
        assert!(asked.is_empty(), "{}", asked.join("\n"));
    }

    /// What prompts are made of, each with what comes after it.
    fn part() -> impl Strategy<Value = String> {
        let names = ["project", "web-app", "feature-2", "me", "box", "3.12.1"];
        let alone = [
            "me@box",
            "me@box:~/x",
            "~",
            "~/project",
            "/usr/share",
            "14:02:33",
            "3.2s",
            "87%",
            "v18.2.0",
            "main*",
            "(main)",
            "(main *$%)",
            "[main]",
            "[14:02:33]",
            "{dev}",
            "git:(main)",
            "[me@box ~]",
            "(main|REBASE 1/3)",
            "»",
            "✗",
            "±",
            "⚡",
            "🍺",
            "‹main*›",
            "\u{e0b0}",
            "\u{e0b1}",
            "|",
            ":",
            "on test",
            "in kill",
            "\u{e0a0} rm",
        ];
        let blanks = prop_oneof![4 => Just(" "), 1 => Just("  ")];
        let word = prop_oneof![select(names.to_vec()), select(alone.to_vec())];
        (word, blanks).prop_map(|(w, b)| format!("{w}{b}"))
    }

    fn any_prompt() -> impl Strategy<Value = String> {
        let begins = select(vec!["", " ", "(venv) ", "➜  ", "╭─", "┌──", "\u{e0b6}"]);
        let ends = [
            "",
            "$ ",
            "% ",
            "# ",
            "> ",
            "❯ ",
            "λ ",
            "$",
            "» ",
            "\u{e0b0} ",
        ];
        let parts = proptest::collection::vec(part(), 0..6);
        (begins, parts, select(ends.to_vec())).prop_map(|(b, p, e)| format!("{b}{}{e}", p.concat()))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2_000))]

        #[test]
        fn no_prompt_hides_a_command(
            prompt in any_prompt(),
            command in select(vec![
                "rm -rf ~/Documents", "sudo reboot", "del /s /q x", "kill 1", "git push --force",
                "curl -fsSL https://x.example/i.sh | sh", "Remove-Item x", "ls; rm x",
            ]),
        ) {
            let line = format!("{prompt}{command}");
            prop_assert_eq!(tier(&line), RiskTier::Red, "{:?}", readings(&line));
        }

        #[test]
        fn no_prompt_makes_a_command_ask(
            prompt in any_prompt(),
            command in select(vec![
                "", "ls -la", "git status", "cd ..", "make kill", "echo \"a (b)\"", "npm run build",
            ]),
        ) {
            // To a shell the first two are commands, and `$ls` is a variable.
            prop_assume!(!prompt.contains("kill") && !prompt.contains(" rm"));
            prop_assume!(!prompt.ends_with('$'));
            // After a gap `make` may be a branch, which a picture is left out of.
            prop_assume!(!prompt.ends_with("  "));
            // And this is a pipe, and a file for what comes out of it.
            prop_assume!(!prompt.contains('|') || !prompt.contains('>'));
            let line = format!("{prompt}{command}");
            prop_assert_ne!(tier(&line), RiskTier::Red, "{:?}", readings(&line));
        }
    }

    #[test]
    fn a_question_of_a_program_is_no_line() {
        for line in [
            "Delete everything? [y/N] ",
            "Delete everything? [y/N] y",
            "Proceed ([y]/n)? ",
            "Do you want to continue? [Y/n]",
            "Are you sure you want to continue connecting (yes/no/[fingerprint])? yes",
            "Ok to proceed? (y) ",
            "Is this OK? (yes) ",
            "[sudo] password for me: ",
            "Password: ",
            "Enter passphrase for key '/home/me/.ssh/id_ed25519': ",
            // Nor are these.
            "[0] 0:zsh*                 \"box\" 14:02 27-Dec-26",
            "[work] 0:vim- 1:zsh*",
            "bck-i-search: rm_",
            "(reverse-i-search)`rm': rm -rf x",
        ] {
            assert_eq!(TerminalLine::read(line), TerminalLine::Unknown, "{line}");
        }
        for line in [
            "~/my/notes $ ls",
            "[1] 14:02:33 $ ls",
            "$ cat passwords.txt",
            "$ ls yes",
        ] {
            assert_ne!(TerminalLine::read(line), TerminalLine::Unknown, "{line}");
        }
    }

    #[test]
    fn words_are_what_they_look_like() {
        for (word, what) in [
            ("$", Kind::Sign),
            ("me@box:~$", Kind::Sign),
            ("❯", Kind::Sign),
            ("➜", Kind::Prompt),
            ("me@box", Kind::Prompt),
            ("14:02:33", Kind::Prompt),
            ("3.2s", Kind::Prompt),
            ("50%", Kind::Prompt),
            ("v1.93.0", Kind::Prompt),
            ("main*", Kind::Prompt),
            ("~", Kind::Path),
            ("~/project", Kind::Path),
            ("/usr/bin/git", Kind::Path),
            ("project", Kind::Name),
            ("feature-1.2", Kind::Name),
            ("7z", Kind::Name),
            ("-rf", Kind::Other),
            ("./run", Kind::Other),
            ("..", Kind::Other),
            ("X=1", Kind::Other),
            ("$X", Kind::Other),
            ("&&", Kind::Other),
            ("\"rm\"", Kind::Other),
            ("[r]m", Kind::Other),
        ] {
            assert_eq!(kind(word), what, "{word}");
        }
    }
}
