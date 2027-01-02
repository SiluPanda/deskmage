//! Filling in a form from a text, such as an application from a CV: where the
//! text is, what to ask the model, and what becomes of its answers.
//!
//! The small model was trained on steps for a screen, one or two at a time.
//! With a form of fifteen fields it lost its way, and what it wrote was not in
//! the text. So here it is asked one question about all fields in view, with
//! the text before it ([`form::question`]). Each line of its answer becomes a
//! step the moment it has ended. The rest needs no model: opening the text,
//! coming back, scrolling on, and saying what was left empty and why.
//!
//! Nobody but the user fills in a password or agrees to something. Those are
//! named at the end, and so is what the text does not say.

use std::cmp::Reverse;
use std::sync::Arc;

use deskmage_core::action::{Action, Condition, Target};
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::platform::PlatformError;
use deskmage_core::runner::StepError;
use deskmage_core::snapshot::{Element, Role, Snapshot};

use super::form::{self, By, Field, Seen, Takes};
use super::orders;
use super::stretches::Stretches;
use super::{Did, TaskView, Turn, json, named, open_dialog, scroll, scrolled, upward, windows};
use crate::task::days::{self, Day};
use crate::task::{has_saved, not_saved, save_button};
use crate::unsent::letter;

mod beside;
mod ending;
mod onward;
mod picking;
mod pressed;
mod told;

use ending::End;
use onward::{Came, Onward};
use picking::{Looking, Picking};
use pressed::{Pressed, refuses};

const WHAT_GOES_IN: &str = "What goes in this form? Tell me after a colon, or say where it is, as in: \
                            fill in this form from my CV.";

/// How much the user is shown of a line that gave orders, in characters.
const SHOWN_OF_AN_ORDER: usize = 120;
/// And how many lines of what a page says is wrong.
const SHOWN_OF_A_PAGE: usize = 3;

/// Fewer fields are no form: a page to sign in, or one to search.
const FIELDS: usize = 3;
/// So often a field is tried.
const TRIES: u32 = 2;
/// So often if the screen changed just then: a browser offers what was typed
/// into such a field before, and takes that away again.
const TRIES_AMID_CHANGES: u32 = 5;
/// So often a button is pressed that did not take it. A page that still glides
/// after it was scrolled moves it away.
const PRESSES: usize = 3;
/// So often it goes on down the page.
const SCROLLS: u32 = 12;
/// So often it looks further down for a form that is not in view.
const LOOKS: u32 = 3;
/// So often it goes on to the next step of a form.
const STEPS: usize = 20;
/// A text of fewer characters says nothing about a person.
const SAYS_LITTLE: usize = 20;
const MAX_TEXT: usize = 12_000;

/// What a text for a form is called.
const TEXTS: [&str; 24] = [
    "cv",
    "resume",
    "résumé",
    "curriculum",
    "profile",
    "document",
    "file",
    "tab",
    "page",
    "note",
    "notes",
    "letter",
    "message",
    "pdf",
    "contact",
    "card",
    "invoice",
    "list",
    "receipt",
    "bill",
    "email",
    "mail",
    "description",
    "article",
];

/// What the user wants of a form.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Wish {
    /// What goes in it, if the request says that itself.
    text: Option<String>,
    /// What the text is called, as in "from my CV".
    source: Option<String>,
    /// What the form is called, as in "the job application".
    form: Vec<String>,
    /// What to press in the end.
    end: End,
}

/// The rest of `s` after the first of `starts`, which are whole words.
fn after<'a>(s: &'a str, starts: &[&str]) -> Option<&'a str> {
    let lower = s.to_ascii_lowercase();
    let found = starts.iter().filter_map(|w| {
        let mut from = 0;
        while let Some(at) = lower[from..].find(w).map(|at| from + at) {
            let whole = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
            let end = at + w.len();
            if whole(lower[..at].chars().next_back()) && whole(lower[end..].chars().next()) {
                return Some((at, end));
            }
            from = end;
        }
        None
    });
    // "fill in" and not "fill", where both are there.
    let first = found.min_by_key(|(at, end)| (*at, Reverse(*end)));
    first.map(|(_, end)| s[end..].trim_start())
}

/// The first words of `s` that can be a name: up to a comma, or an "and".
fn name_at(s: &str) -> Option<String> {
    const OWN: [&str; 9] = [
        "the", "my", "this", "that", "a", "an", "his", "her", "their",
    ];
    const ENDS: [&str; 14] = [
        "and", "then", "with", "from", "using", "in", "on", "for", "but", "so", "as", "to", "is",
        "at",
    ];
    let end = s.find([',', '.', ';', ':', '!', '?', '\n']);
    let words = s[..end.unwrap_or(s.len())].split_whitespace();
    let words = words.skip_while(|w| OWN.contains(&&*w.to_ascii_lowercase()));
    let words = words.take_while(|w| !ENDS.contains(&&*w.to_ascii_lowercase()));
    let name: Vec<&str> = words.take(4).collect();
    let name = label_key(&name.join(" "));
    (!name.is_empty()).then_some(name)
}

impl Wish {
    fn read(request: &str) -> Option<Wish> {
        const FILL: [&str; 9] = [
            "fill in",
            "fill out",
            "filling in",
            "filling out",
            "fill",
            "complete",
            "fill up",
            "apply for",
            "apply to",
        ];
        const FORMS: [&str; 7] = [
            "form",
            "application",
            "questionnaire",
            "registration",
            "survey",
            "claim",
            "enrolment",
        ];
        // "Fill in the expense report from the receipt" says it, whatever the
        // form is called. But not of these: a part of a form, or none.
        const FILL_IN: [&str; 4] = ["fill in", "fill out", "filling in", "filling out"];
        const NO_FORMS: [&str; 24] = [
            "name",
            "address",
            "email",
            "phone",
            "number",
            "date",
            "field",
            "box",
            "cell",
            "column",
            "row",
            "table",
            "sheet",
            "spreadsheet",
            "gap",
            "background",
            "shape",
            "color",
            "colour",
            "drawing",
            "picture",
            "word",
            "sentence",
            "story",
        ];
        const REMARKS: [&str; 13] = [
            "important",
            "note",
            "please note",
            "nb",
            "ps",
            "attention",
            "remember",
            "reminder",
            "warning",
            "edit",
            "update",
            "correction",
            "one more thing",
        ];
        const DETAILS: [&str; 6] = ["details", "information", "data", "info", "facts", "text"];
        // "Answer this mail. Dear Ann, please fill in the form"
        let is_said = |what: &&str| what.len() > letter(request).len();
        let what = after(request, &FILL).filter(is_said)?;
        let form = name_at(what)?;
        let form: Vec<String> = form.split(' ').map(str::to_string).collect();
        let is_form = |w: &String| FORMS.iter().any(|f| w.starts_with(f));
        let fill_in = after(request, &FILL_IN).is_some_and(|rest| rest == what);
        let other = |w: &String| NO_FORMS.contains(&w.strip_suffix('s').unwrap_or(w));
        let surely = form.iter().any(is_form);
        if !surely && (!fill_in || form.iter().any(other)) {
            return None;
        }
        let is = |s: &str, words: &[&str]| {
            let name = name_at(s).unwrap_or_default();
            name.split(' ').any(|w| words.contains(&w))
        };
        // "… the form: Dana Whitfield, dana@example.com", but not "… from my
        // CV. Important: do not submit it".
        let is_remark = |before: &str| {
            let last = before.rsplit(['.', '!', '?', ',', ';', '(', '\n']).next();
            let source = after(before, &["from", "with", "using"]);
            source.is_some_and(|s| is(s, &TEXTS))
                && last.is_some_and(|l| REMARKS.contains(&&*label_key(l)))
        };
        let colon = what.split_once(':').filter(|(s, _)| !is_remark(s));
        let after_colon = colon.map_or("", |(_, t)| t);
        let given = Some(after_colon.trim()).filter(|t| !t.is_empty());
        // "with the details in my CV", but "with the name Dana Whitfield" says
        // it all.
        let with = after(what, &["with", "using"]);
        let details = with.filter(|s| is(s, &DETAILS));
        let with = match details {
            Some(s) => after(s, &["in", "from", "on", "of"]),
            None => with,
        };
        // "With my notes", but not "with a note that we come by train".
        let is_a_text = |s: &str| is(s, &TEXTS) && !told::has_to_be_written(s);
        let (named, given) = match with {
            Some(s) if given.is_none() && details.is_none() && !is_a_text(s) => (None, Some(s)),
            s => (s, given),
        };
        let source = after(what, &["from"]).or(named).filter(|_| given.is_none());
        // "Read my CV, then fill in the application."
        let read_first = || {
            let mut rest = &request[..request.len() - what.len()];
            let mut last = None;
            while let Some(s) = after(rest, &["read", "open", "look at", "take", "use"]) {
                let read = after(rest, &["read"]) == Some(s);
                let a_text = read || is(s, &TEXTS);
                let a_text = a_text && !is(s, &["page", "form", "application"]);
                last = a_text.then(|| name_at(s)).flatten().or(last);
                rest = s;
            }
            last.filter(|_| given.is_none())
        };
        let source = source.and_then(name_at).or_else(read_first);
        if !surely && source.is_none() {
            return None;
        }
        // Here only what a text says goes in a form. A model that goes step by
        // step finds the words for "ask them for a quote".
        if after_colon.is_empty() && source.is_none() && told::has_to_be_written(request) {
            return None;
        }
        // "… for Anna Berg, 2 people, with a window seat": not only that seat.
        let least = if after_colon.is_empty() {
            1
        } else {
            told::ENOUGH
        };
        let given = given.map(|given| {
            let before = request.split(given).next().unwrap_or_default();
            if told::facts(before) < least {
                given
            } else {
                request
            }
        });
        Some(Wish {
            text: given.map(str::to_string),
            source,
            end: End::read(request, what, after_colon, &form),
            form,
        })
    }
}

/// Does `request` say to send a form? `None`: it is about something else.
pub(crate) fn says_to_send(request: &str) -> Option<bool> {
    Some(Wish::read(request)?.end.sends())
}

/// Whether nothing was done yet that worked. A page that was still loading at
/// the first look is seen at the next.
fn is_untouched(did: &[Did]) -> bool {
    did.iter().all(|d| match d {
        Did::Step { failed, .. } => failed.is_some() || is_a_wait(d),
        _ => false,
    })
}

/// Whether the page was scrolled just now, and did not move.
fn is_stuck(did: &[Did]) -> bool {
    matches!(did.last(), Some(Did::Step { action, idle: true, .. })
        if matches!(**action, Action::Scroll { .. }))
}

/// Whether the last step was to press something, and that failed.
fn did_not_press(did: &[Did]) -> bool {
    matches!(did.last(), Some(Did::Step { action, failed: Some(_), .. })
        if matches!(**action, Action::Press { .. }))
}

fn tries(e: &StepError) -> u32 {
    match e {
        StepError::Token(_) | StepError::Shifted(_) => TRIES_AMID_CHANGES,
        _ => TRIES,
    }
}

fn is_a_wait(d: &Did) -> bool {
    matches!(d, Did::Step { action, .. } if matches!(**action, Action::WaitFor { .. }))
}

/// A page may draw what is in it a moment after it has loaded. `None`: that
/// took long enough, or there is something to press or to fill in.
fn wait_for_a_page(view: &TaskView) -> Option<Next> {
    const TIMES: usize = 4;
    const EACH_MS: u32 = 500;
    let elements = &view.screen.as_deref()?.elements;
    let waits = view.did.iter().filter(|d| is_a_wait(d)).count();
    let is_empty = on_the_page(elements)?.1 == 0;
    (is_empty && waits < TIMES && is_untouched(&view.did)).then(|| {
        Next::Say(json(&Action::WaitFor {
            any: vec![Condition::AxChanged(true)],
            all: Vec::new(),
            timeout_ms: EACH_MS,
        }))
    })
}

/// How much is on the page, and how much of that is to press or to fill in.
fn on_the_page(elements: &[Element]) -> Option<(usize, usize)> {
    let page = elements.iter().position(|e| e.role == Role::WebArea)?;
    let inside = (page + 1..elements.len()).filter(|i| upward(elements, *i).any(|a| a == page));
    let of_use = |i: &usize| {
        let role = &elements[*i].role;
        role.is_activatable() || role.is_text_input()
    };
    let inside: Vec<usize> = inside.collect();
    Some((inside.len(), inside.iter().filter(|i| of_use(i)).count()))
}

/// The one of `choices` that `said` begins with, if it names no other. ("Not
/// applicable" does not mean "Applicable".)
fn meant<'a>(said: &str, choices: &'a [String]) -> Option<&'a str> {
    let said = format!(" {} ", label_key(said));
    let at = |c: &String| {
        let key = label_key(c);
        let at = said.find(&format!(" {key} "));
        at.filter(|_| !key.is_empty())
    };
    let mut named = choices.iter().filter_map(|c| Some((at(c)?, c)));
    let (at, only) = named.next().filter(|_| named.next().is_none())?;
    (at == 0).then_some(&**only)
}

/// The names of the same thing.
fn also_called(name: &str) -> Vec<&str> {
    const CV: [&str; 4] = ["cv", "resume", "résumé", "curriculum vitae"];
    match CV.iter().any(|c| label_key(c) == name) {
        true => CV.to_vec(),
        false => vec![name],
    }
}

/// What opens the thing called `name`: a tab before a link, and that before
/// the rest. `None` if there is none, or if two of a kind have it.
fn opener<'a>(elements: &'a [Element], name: &str) -> Option<&'a Element> {
    opener_among(elements.iter(), name)
}

/// The same, where not all of them come into question.
fn opener_among<'a>(
    elements: impl Iterator<Item = &'a Element>,
    name: &str,
) -> Option<&'a Element> {
    let kind = |r: &Role| match r {
        Role::Tab => Some(0),
        Role::Link => Some(1),
        Role::Button | Role::RadioButton => Some(2),
        Role::Row | Role::MenuItem => Some(3),
        _ => None,
    };
    let calls = |e: &Element| {
        let key = format!(" {} ", label_key(&e.label));
        let names = also_called(name);
        names
            .iter()
            .any(|n| key.contains(&format!(" {} ", label_key(n))))
    };
    let all = elements.filter(|e| e.enabled && calls(e));
    let mut all: Vec<(i32, &Element)> = all.filter_map(|e| Some((kind(&e.role)?, e))).collect();
    all.sort_by_key(|(k, _)| *k);
    match &all[..] {
        [] => None,
        [(a, e), (b, other), ..] if a == b && e.label != other.label => None,
        [(_, e), ..] => Some(e),
    }
}

/// What the window in front is called.
fn title(screen: &Snapshot) -> &str {
    let app = screen.apps.first();
    app.and_then(|(_, a)| a.window_title.as_deref())
        .unwrap_or_default()
}

/// The form in front, and its fields. `least`: fewer are none.
fn in_front(screen: &Snapshot, least: usize, seen: &Seen) -> Vec<Field> {
    let elements = &screen.elements;
    let (_, front) = windows(elements, title(screen));
    let dialog = open_dialog(elements, front);
    let least = if dialog.is_some() { FIELDS } else { least };
    let front = dialog.or(front);
    let is_in_front = |i: usize| front.is_none_or(|f| upward(elements, i).any(|a| a == f));
    let pages = (0..elements.len()).filter(|i| {
        elements[*i].role == Role::WebArea
            && (elements[*i].source != elements[0].source || is_in_front(*i))
    });
    let forms = pages.map(|p| beside::without(elements, form::read_again(elements, p, seen)));
    let form = forms.max_by_key(Vec::len).filter(|f| !f.is_empty());
    // Around a page is only what the browser itself has. On a Mac, three of
    // Chrome's buttons there open lists, as fields do.
    let is_a_page = |i: usize| elements[i].role == Role::WebArea && is_in_front(i);
    let front = front.filter(|_| !(0..elements.len()).any(is_a_page));
    let form = form.or_else(|| Some(form::read_again(elements, front?, seen)));
    form.filter(|f| f.len() >= least).unwrap_or_default()
}

/// Whether the lower edge of the page cuts `f` off, and all of it is in view
/// once that was scrolled on.
fn is_cut_off(elements: &[Element], f: &Field) -> bool {
    let Some(((page, seen, by), group)) = scrolled(elements).zip(f.group) else {
        return false;
    };
    if !upward(elements, group).any(|a| elements[a].token == page.token) {
        return false;
    }
    let group = elements[group].frame;
    let below = group.max_y() - seen.max_y();
    below > 0.0 && below <= by && group.y - seen.y >= by
}

/// What is known of a question.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Known {
    /// To be written, and how often that was tried.
    Write(String, u32),
    /// It is a list, and has only these.
    Choices(Vec<String>),
    Set,
    /// It had something in it before.
    Full,
    /// The model said what is no date of the text. It gets it right more
    /// often if it is asked about nothing else.
    Again,
    /// The text does not say it.
    Unsaid,
    /// It is not for a model.
    Yours,
    Failed,
}

/// What comes next.
#[derive(Clone, Debug, PartialEq)]
pub enum Next {
    /// These lines, as if a model had said them.
    Say(String),
    /// Ask these, one after the other. Each line of an answer goes to
    /// [`Filling::line`].
    Ask(Vec<Question>),
    /// Hear the answer to the end, and look here again.
    Wait,
}

/// What a page says that did not take the form, or may not have.
#[derive(Clone, Debug, Default)]
struct Says {
    lines: Vec<String>,
    /// It says what is wrong.
    refuses: bool,
}

/// A question to the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub system: &'static str,
    pub turns: Vec<Turn>,
    pub grammar: String,
}

/// A form being filled in.
#[derive(Clone)]
pub struct Filling {
    pub request: String,
    wish: Wish,
    text: Option<Arc<str>>,
    /// As the task has it.
    today: Option<String>,
    /// Lines of it that gave orders: the model does not see them.
    left_out: Vec<String>,
    /// The name of each question, and its key.
    known: Vec<(String, String, Known)>,
    /// The headings around the text: none is about what is below another.
    headings: Vec<String>,
    /// The fields that the model was asked about, in the order of the lines.
    asked: Vec<Field>,
    /// Those that ask how long something took, a question for each.
    how_long: Vec<(Field, Stretches)>,
    /// The steps since the last look, and which question each is for.
    sent: Vec<(Action, String)>,
    /// The text was opened a moment ago, and this leads back.
    opened: bool,
    back: Option<String>,
    scrolls: u32,
    /// What the window was called when the form was scrolled on.
    page: Option<String>,
    /// "Save" was pressed, or whatever ends it here.
    ended: Option<Pressed>,
    /// It did not take that.
    unpressed: Option<String>,
    /// It took that, and nothing shows that anything came of it.
    unseen: bool,
    /// Something does, but the form is still there.
    says: Option<Says>,
    /// The fields that the form needs and that were empty when they were last in
    /// view: the keys. And the names of those that nobody said anything of.
    needs: Vec<String>,
    lacks: Vec<String>,
    /// Lists that the model was asked about with their entries: the keys.
    offered: Vec<String>,
    /// The boxes that it was asked about, each time: the key of the question,
    /// and what they are called.
    boxes: Vec<(String, Vec<String>)>,
    /// The page did not take what is in this field: its key, and its name.
    refused: Vec<(String, String)>,
    /// Numbers that the model came to by itself.
    guessed: Vec<String>,
    /// The page still does not take it.
    refuses: bool,
    /// What was written in last.
    last: Option<String>,
    /// Numbers that were written with commas: the question, and the number
    /// without them.
    grouped: Vec<(String, String)>,
    /// The buttons that were pressed to end it, and how often what leads to the
    /// text was.
    ends: Vec<String>,
    opens: usize,
    /// What leads to the next step of the form was pressed.
    onward: Option<Onward>,
    /// How many steps are behind this one, and how often that was pressed here.
    steps: usize,
    tries_on: usize,
    /// It was pressed, and this step stays.
    held: Option<String>,
    /// The button right after the last field in view, if it may end the form by
    /// that, and how often the page was scrolled back to it.
    may_end: Option<(String, u64)>,
    climbs: u32,
    /// How often it looked for the form further down the page.
    looks: u32,
    seen: Seen,
    /// The fields that offer entries as one types: their keys.
    suggests: Vec<String>,
    picking: Option<Picking>,
    looking: Option<Looking>,
    /// Numbers that were counted up to: the key of the question, the number, and
    /// how often that was tried.
    counted: Vec<(String, String, u32)>,
    /// Names of fields that show another number or day than they should.
    wrong: Vec<String>,
    /// The fields that were seen: what each is called, and which element it was
    /// last.
    same: Vec<(String, u64)>,
    /// The page shows what was written in its fields.
    shows: bool,
}

fn ask(question: &str) -> Next {
    Next::Say(format!("Question: {question}\n"))
}

/// "1150" for "1,150". `None`: it is no number with such commas.
fn without_commas(value: &str) -> Option<String> {
    let (whole, part) = value.split_once('.').unwrap_or((value, "0"));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (first, groups) = whole.split_once(',')?;
    let fits = digits(first) && first.len() <= 3 && digits(part);
    let fits = fits && groups.split(',').all(|g| g.len() == 3 && digits(g));
    fits.then(|| value.replace(',', ""))
}

/// What a field is known by: its name, and which of that name it is.
fn key(f: &Field) -> String {
    match f.nth {
        0 => label_key(&f.name),
        n => format!("{} {SECOND}{n}", label_key(&f.name)),
    }
}

/// No label has this in its key.
const SECOND: char = '#';

/// Whether `f` is one that something is written in.
fn is_text(f: &Field) -> bool {
    matches!(f.takes, Takes::Text | Takes::Number | Takes::Year)
}

impl Filling {
    /// `None`: `request` is about no form.
    pub fn new(request: &str) -> Option<Filling> {
        let wish = Wish::read(request)?;
        Some(Filling {
            request: request.into(),
            text: wish.text.as_deref().map(Arc::from),
            wish,
            today: None,
            left_out: Vec::new(),
            known: Vec::new(),
            headings: Vec::new(),
            asked: Vec::new(),
            how_long: Vec::new(),
            sent: Vec::new(),
            opened: false,
            back: None,
            scrolls: 0,
            page: None,
            ended: None,
            unpressed: None,
            unseen: false,
            says: None,
            needs: Vec::new(),
            lacks: Vec::new(),
            offered: Vec::new(),
            boxes: Vec::new(),
            refused: Vec::new(),
            guessed: Vec::new(),
            grouped: Vec::new(),
            refuses: false,
            last: None,
            ends: Vec::new(),
            opens: 0,
            onward: None,
            steps: 0,
            tries_on: 0,
            held: None,
            may_end: None,
            climbs: 0,
            looks: 0,
            seen: Seen::default(),
            suggests: Vec::new(),
            picking: None,
            looking: None,
            counted: Vec::new(),
            wrong: Vec::new(),
            same: Vec::new(),
            shows: false,
        })
    }

    /// Whether this is the form of the task in `view`, which goes on. Its "in a
    /// month" may be a date on one page of it, and not on another.
    pub fn is_of(&self, view: &TaskView) -> bool {
        let dated = |request: &str| days::dated(request, view.today.as_deref()?);
        let is_it = self.request == view.request
            || dated(&self.request).as_ref() == Some(&view.request)
            || dated(&view.request).as_ref() == Some(&self.request);
        is_it && !view.did.is_empty()
    }

    /// Whether anything is known of the form's fields: the model was asked.
    pub fn has_asked(&self) -> bool {
        !self.known.is_empty()
    }

    /// Whether all of the text in front is of use now, with what is out of
    /// view. It can be what goes in the form, or say what came of the last
    /// press. To know that, it is read just before that press, too: this looks
    /// ahead whether that comes next, so it takes a copy.
    pub fn reads(mut self, view: &TaskView) -> bool {
        if self.reads_a_source(view) {
            return true;
        }
        match self.ended.as_ref().zip(view.screen.as_deref()) {
            Some((pressed, now)) if !did_not_press(&view.did) => {
                !pressed.shows_in(now) || !pressed.is_said_in(&now.elements)
            }
            _ => {
                self.next(view, false);
                self.ended.is_some()
            }
        }
    }

    /// Whether the text in front can be what goes in the form.
    fn reads_a_source(&self, view: &TaskView) -> bool {
        let Some(source) = self.wish.source.as_deref() else {
            return false;
        };
        match view.did.last() {
            _ if is_untouched(&view.did) => true,
            Some(Did::Step { action, .. }) => match &**action {
                Action::Press { target } => target.label.as_deref().is_some_and(|l| {
                    let key = format!(" {} ", label_key(l));
                    let names = also_called(source);
                    names
                        .iter()
                        .any(|n| key.contains(&format!(" {} ", label_key(n))))
                }),
                _ => false,
            },
            _ => false,
        }
    }

    /// What the user wants, without what goes in the form.
    fn asks(&self) -> &str {
        let given = self.wish.text.as_deref();
        let before = given.and_then(|text| self.request.split(text).next());
        // It can say all in one.
        let before = before.filter(|b| !b.is_empty());
        before.unwrap_or(&self.request)
    }

    /// Whether some boxes of `f` were out of view when the model was asked
    /// about it.
    fn has_more_boxes(&self, f: &Field) -> bool {
        let key = key(f);
        let times = self.boxes.iter().filter(|(k, _)| *k == key);
        let times: Vec<&Vec<String>> = times.map(|(_, boxes)| boxes).collect();
        let is_new = |b: &String| !times.iter().any(|boxes| boxes.contains(b));
        // A page can also call them something else each time.
        times.len() < SCROLLS as usize && f.boxes().iter().any(is_new)
    }

    /// Whether `screen` is further down the page with the form. There may be
    /// one long question in view, or none.
    fn is_further_down(&self, screen: &Snapshot) -> bool {
        let page = self.page.as_deref().filter(|p| !p.is_empty());
        page == Some(title(screen))
    }

    /// The form in front, if there is one.
    fn form(&mut self, view: &TaskView, screen: &Snapshot) -> Vec<Field> {
        let further = self.is_further_down(screen);
        let mut fields = in_front(screen, if further { 1 } else { FIELDS }, &self.seen);
        self.tell_apart(view, &screen.elements, &mut fields);
        fields
    }

    /// A form for two guests has two fields called "First name". Each of `fields`
    /// gets to know which of its name it is.
    fn tell_apart(&mut self, view: &TaskView, elements: &[Element], fields: &mut [Field]) {
        let names: Vec<String> = fields.iter().map(|f| label_key(&f.name)).collect();
        let ids = fields.iter().map(|f| elements[f.at[0]].identity);
        let ids: Vec<u64> = ids.collect();
        let was_scrolled = matches!(
            view.did.last(),
            Some(Did::Step { action, failed: None, .. }) if matches!(**action, Action::Scroll { .. })
        );
        let mut nth: Vec<Option<usize>> = Vec::new();
        for (name, id) in names.iter().zip(&ids) {
            let mut all = self.same.iter().filter(|(n, _)| n == name);
            nth.push(all.position(|(_, i)| i == id));
        }
        for n in 0..fields.len() {
            if nth[n].is_none() {
                let all: Vec<usize> = (0..self.same.len())
                    .filter(|s| self.same[*s].0 == names[n])
                    .collect();
                // Some pages make a field anew. But where the page was scrolled,
                // and this one is empty, it is not the one that was filled in.
                let is_it = |k: &usize| {
                    let taken = names
                        .iter()
                        .zip(&nth)
                        .any(|(m, at)| *m == names[n] && *at == Some(*k));
                    let mut f = fields[n].clone();
                    f.nth = *k;
                    let was = self.same[all[*k]].1;
                    let is_another = was_scrolled
                        && self.shows
                        && is_text(&f)
                        && f.is_empty()
                        && self
                            .known
                            .iter()
                            .any(|(_, id, now)| *id == key(&f) && *now == Known::Set)
                        && !elements.iter().any(|e| e.identity == was);
                    !taken && !is_another
                };
                let found = (0..all.len()).find(is_it);
                match found {
                    Some(k) => self.same[all[k]].1 = ids[n],
                    None => self.same.push((names[n].clone(), ids[n])),
                }
                nth[n] = Some(found.unwrap_or(all.len()));
            }
            fields[n].nth = nth[n].unwrap_or(0);
        }
        for f in fields.iter().filter(|f| is_text(f) && !f.is_empty()) {
            self.shows |= self.about(&key(f)) == Some(&mut Known::Set);
        }
    }

    fn about(&mut self, key: &str) -> Option<&mut Known> {
        let mut all = self.known.iter_mut();
        all.find(|(_, k, _)| k == key).map(|(_, _, known)| known)
    }

    fn learn(&mut self, f: &Field, now: Known) {
        let key = key(f);
        match self.about(&key) {
            Some(known) => *known = now,
            None => self.known.push((f.name.clone(), key, now)),
        }
    }

    /// Takes in what became of the steps that were sent.
    fn look_back(&mut self, did: &[Did]) {
        let sent = std::mem::take(&mut self.sent);
        let same = |d: &Did, (action, _): &(Action, String)| match (d, action) {
            (Did::Step { action: a, .. }, Action::SetValue { target, value }) => {
                let label = |t: &deskmage_core::action::Target| t.label.clone();
                matches!(&**a, Action::SetValue { target: t, value: v }
                    if v == value && label(t) == label(target))
            }
            (Did::Step { action: a, .. }, Action::Press { target }) => {
                matches!(&**a, Action::Press { target: t } if t.label == target.label)
            }
            _ => false,
        };
        // They stopped at the first that failed.
        let ran = (0..=sent.len()).rev().find(|n| {
            let last = did.len().checked_sub(*n).map(|at| &did[at..]);
            last.is_some_and(|l| l.iter().zip(&sent).all(|(d, s)| same(d, s)))
        });
        let ran = ran.unwrap_or(0);
        let did = &did[did.len() - ran..];
        let mut keys: Vec<&String> = sent.iter().map(|(_, key)| key).collect();
        // A field may take several steps, one after the other: a box each.
        keys.dedup();
        for key in keys {
            let of_it = |i: &usize| sent[*i].1 == *key;
            let all = (0..sent.len()).filter(of_it).count();
            let its: Vec<&Did> = (0..ran).filter(of_it).map(|i| &did[i]).collect();
            let failed = its.iter().find_map(|d| match d {
                Did::Step { failed, .. } => failed.as_ref(),
                _ => None,
            });
            let offered = self.offered.contains(key);
            let Some(known) = self.about(key) else {
                continue;
            };
            *known = match (failed, &*known) {
                // It was emptied again.
                (None, Known::Write(v, _)) if v.is_empty() && its.len() == all => Known::Unsaid,
                (None, _) if its.len() == all => Known::Set,
                // It was not tried: the one before it failed.
                (None, Known::Write(v, n)) => Known::Write(v.clone(), n.saturating_sub(1)),
                (None, known) => known.clone(),
                (Some(StepError::Platform(PlatformError::NoSuchChoice { choices, .. })), _) => {
                    match &*known {
                        // It was asked with those before.
                        _ if offered => Known::Failed,
                        // "Master's degree in Economics" for "Master's degree".
                        // That the page had changed before does not count.
                        Known::Write(v, _) if meant(v, choices).is_some_and(|m| m != v) => {
                            Known::Write(meant(v, choices).unwrap_or_default().into(), 1)
                        }
                        _ => Known::Choices(choices.clone()),
                    }
                }
                (Some(e), Known::Write(v, n)) if *n < tries(e) => Known::Write(v.clone(), *n),
                (Some(_), _) => Known::Failed,
            };
        }
    }

    /// The steps that write what is known for `f`.
    fn write(&mut self, elements: &[Element], f: &Field) -> String {
        let id = key(f);
        let Some(Known::Write(value, tries)) = self.about(&id) else {
            return String::new();
        };
        *tries += 1;
        let plain = without_commas(value);
        let steps = form::steps(elements, f, value);
        let shows_it = f
            .holds
            .as_deref()
            .is_some_and(|h| label_key(h) == label_key(value));
        let counted = (f.by == By::Counting).then(|| (id.clone(), value.clone(), *tries));
        self.counted.extend(counted.filter(|_| !steps.is_empty()));
        self.grouped.extend(plain.map(|p| (id.clone(), p)));
        if steps.is_empty() {
            // Nobody can press "+" for two and a half, nor a time that is gone.
            let is_there = match f.by {
                By::Counting | By::Buttons => shows_it,
                _ => true,
            };
            self.learn(f, if is_there { Known::Set } else { Known::Failed });
        }
        let mut out = String::new();
        for s in steps {
            out.push_str(&json(&s));
            self.sent.push((s, id.clone()));
            self.last = Some(id.clone());
        }
        out
    }

    /// A line of the model's answer to question `of`, as the steps that it
    /// comes to.
    pub fn line(&mut self, screen: &Snapshot, of: usize, line: &str) -> String {
        // What opens something waits until all the rest is written.
        let answered = self.hear(of, line);
        let answered = answered.filter(|f| !self.opens(f) && f.by != By::Looking);
        answered.map_or(String::new(), |f| self.write(&screen.elements, &f))
    }

    /// Takes in a line of the model's answer to question `of`: which field it
    /// is for.
    pub fn hear(&mut self, of: usize, line: &str) -> Option<Field> {
        let first = usize::from(!self.asked.is_empty());
        if let Some(n) = of.checked_sub(first) {
            let (f, stretches) = self.how_long.get_mut(n)?;
            let long = stretches.line(line)?;
            let f = f.clone();
            self.learn(&f, long.map_or(Known::Unsaid, |v| Known::Write(v, 0)));
            return Some(f);
        }
        let (n, said) = form::answer(line)?;
        let f = n.checked_sub(1).and_then(|n| self.asked.get(n)).cloned()?;
        let text = self.text.clone().unwrap_or_default();
        let value = said.and_then(|said| form::wanted(&f, said, &text, self.today.as_deref()));
        let all = |v: String| form::all_of_its_list(&f, &v, &text, self.asks()).unwrap_or(v);
        let value = value.map(all);
        let tries = match self.about(&key(&f)) {
            Some(Known::Choices(_)) => 1,
            _ => 0,
        };
        if let (Takes::Number, Some(sum), Some(_)) = (&f.takes, said, &value)
            && !form::has_all_numbers(&text, sum)
        {
            self.guessed.push(f.name.clone());
        }
        let once = !matches!(self.about(&key(&f)), Some(Known::Again));
        let a_date = matches!(f.takes, Takes::Day | Takes::Month);
        match value {
            Some(v) => self.learn(&f, Known::Write(v, tries)),
            None if once && a_date && said.is_some() => self.learn(&f, Known::Again),
            // What the page did not take is still in it.
            None if !once && !a_date => self.learn(&f, Known::Write(String::new(), tries)),
            // None of the boxes that came into view later.
            None if self.about(&key(&f)) == Some(&mut Known::Set) => {}
            None if (f.is_a_start() || f.by == By::Buttons) && !f.is_empty() => {
                self.learn(&f, Known::Full)
            }
            None => self.learn(&f, Known::Unsaid),
        }
        Some(f)
    }

    /// Presses `e` and nothing more.
    fn press(e: &Element) -> Next {
        Next::Say(json(&Action::Press { target: named(e) }))
    }

    /// What to ask where the text says nothing of any field, and none of them had
    /// anything in it. There is nothing to send or to save then.
    fn says_nothing(&self) -> Option<Next> {
        let mut known = self.known.iter().map(|(_, _, k)| k);
        let nothing = known.clone().any(|k| *k == Known::Unsaid)
            && known.all(|k| matches!(k, Known::Unsaid | Known::Yours));
        nothing.then(|| ask(WHAT_GOES_IN))
    }

    /// The way to the text, from the form.
    fn open_the_text(&mut self, elements: &[Element]) -> Next {
        let Some(source) = self.wish.source.clone() else {
            return ask(WHAT_GOES_IN);
        };
        let Some(e) = opener(elements, &source) else {
            return ask(&format!(
                "I cannot see {source:?} here. Please open it in a tab beside the form, or tell me \
                 after a colon what goes in the form."
            ));
        };
        if self.opens >= PRESSES {
            return ask(&format!(
                "I cannot open {:?}. Please open it yourself, or tell me after a colon what goes \
                 in the form.",
                e.label
            ));
        }
        self.opens += 1;
        self.back = back_from(elements, e, &self.wish.form);
        self.opened = true;
        Self::press(e)
    }

    /// Whether the request says itself what goes in the form, and that is taken
    /// now. In "for Anna Berg from Hamburg, 2 people" nothing else has it, unless
    /// there is a "Hamburg" to open here.
    fn takes_the_request(&mut self, elements: &[Element]) -> bool {
        let source = self.wish.source.as_deref().unwrap_or_default();
        let is_a_text = source.split(' ').any(|w| TEXTS.contains(&w));
        let is_here = !source.is_empty() && opener(elements, source).is_some();
        if is_a_text || is_here || told::facts(&self.request) < told::ENOUGH {
            return false;
        }
        self.wish.source = None;
        self.wish.text = Some(self.request.clone());
        self.text = Some(Arc::from(&*self.request));
        true
    }

    /// The way to the form, which is not in view. `None`: a model may find it.
    fn find_the_form(&mut self, view: &TaskView, screen: &Snapshot) -> Option<Next> {
        let elements = &screen.elements;
        let back = self.back.as_deref().and_then(|b| {
            let mut all = elements.iter().filter(|e| e.enabled && e.label == b);
            all.find(|e| e.role.is_activatable())
        });
        if let Some(back) = back {
            return Some(Self::press(back));
        }
        // A button that is called so can also send the form, or empty it.
        let leads = |e: &&Element| e.role != Role::Button || beside::may_lead_to_one(&e.label);
        let mut words = self.wish.form.iter().rev();
        let way = words.find_map(|w| opener_among(elements.iter().filter(leads), w));
        // It is there already.
        let way = way.filter(|e| !(e.role == Role::Tab && e.selected));
        if way.is_some_and(|e| e.role == Role::Tab) {
            return way.map(Self::press);
        }
        let way = way.map(Self::press);
        wait_for_a_page(view)
            .or_else(|| self.look_down(view, screen, way.is_none()))
            .or(way)
    }

    /// The step that brings more of the page into view, if the form may be there.
    /// `is_lost`: nothing else leads to it.
    fn look_down(&mut self, view: &TaskView, screen: &Snapshot, is_lost: bool) -> Option<Next> {
        /// So much room a field needs above it for its name.
        const NAME: f64 = 80.0;
        /// One with less on it says no more than that it loads.
        const LITTLE: usize = 3;
        let elements = &screen.elements;
        let (page, seen, by) = scrolled(elements)?;
        let is_there =
            on_the_page(elements).is_some_and(|(all, of_use)| of_use > 0 || all > LITTLE);
        let at = page.token.index as usize;
        let is_a_page = upward(elements, at).any(|a| elements[a].role == Role::WebArea)
            || (at + 1..elements.len())
                .any(|i| elements[i].role == Role::WebArea && upward(elements, i).any(|a| a == at));
        if !is_there || !is_a_page || self.looks >= LOOKS || is_stuck(&view.did) {
            return None;
        }
        // A page that is called like the form, or has the first of its fields.
        let some = in_front(screen, 1, &self.seen);
        let is_called_so = || {
            let headings = elements.iter().filter(|e| e.role == Role::Heading);
            let mut names = headings.map(|e| &*e.label).chain([title(screen)]);
            names.any(|name| {
                let name = label_key(name);
                let mut words = name.split(' ');
                words.any(|w| self.wish.form.iter().any(|f| f == w))
            })
        };
        if some.is_empty() && !is_lost && !is_called_so() {
            return None;
        }
        // What is in view of the form stays there.
        let tops = some
            .iter()
            .flat_map(|f| f.at.iter().copied().chain(f.group));
        let top = tops.map(|i| elements[i].frame.y).reduce(f64::min);
        let by = top.map_or(by, |top| by.min(top - seen.y - NAME));
        if by < NAME {
            // It fills the page, or it is none.
            if is_called_so() && !self.is_further_down(screen) {
                self.page = Some(title(screen).to_string());
                // A window without a title is never the one of that page.
                if self.is_further_down(screen) {
                    return self.next(view, false);
                }
            }
            return None;
        }
        self.looks += 1;
        #[allow(clippy::cast_possible_truncation)]
        Some(Next::Say(json(&Action::Scroll {
            target: Some(Target::token(page.token)),
            dx: 0,
            dy: by as i32,
        })))
    }

    /// What to do on this screen. `None`: whatever the model thinks. `hears`:
    /// the model is still answering the last questions.
    pub fn next(&mut self, view: &TaskView, hears: bool) -> Option<Next> {
        let screen = view.screen.as_deref()?;
        let elements = &screen.elements;
        self.look_back(&view.did);
        if let Some(next) = self.pick(elements, hears) {
            return Some(next);
        }
        if self.is_looking(elements) {
            return None;
        }
        self.seen.marks |= form::marks(elements);
        let missed = did_not_press(&view.did);
        self.today.clone_from(&view.today);
        if (std::mem::take(&mut self.opened) && !missed) || is_untouched(&view.did) {
            self.read(view);
        }
        if let Some(mut pressed) = self.ended.take() {
            self.unseen = !missed && !pressed.shows_in(screen) && !pressed.is_told(view);
            let fields = self.form(view, screen);
            self.says = None;
            if missed {
                self.unpressed = Some(pressed.button.clone());
            } else {
                self.find_emptied(&fields, true);
                let is_said = self.unseen || pressed.is_said(view);
                self.says = (!is_said)
                    .then(|| self.still_there(&pressed, screen, &fields))
                    .flatten();
            }
            let goes_on = missed || self.is_to_write(&fields);
            let goes_on = goes_on || self.asks_for_another(elements, &fields);
            if !goes_on || self.ends.len() >= PRESSES {
                // Where it points at a field or says what is wrong, that is what
                // came of it.
                let may_come = self.says.as_ref().is_some_and(|s| !s.refuses);
                let waits = (self.unseen || may_come) && !self.refuses;
                let wait = waits.then(|| pressed.wait(&view.did)).flatten();
                self.ended = (!missed).then_some(pressed);
                return Some(wait.map_or_else(|| self.done(view), |w| Next::Say(json(&w))));
            }
        }
        if let Some(next) = self.step_on(view, screen, missed) {
            return Some(next);
        }
        let fields = self.form(view, screen);
        if fields.is_empty() && !self.is_further_down(screen) {
            return match self.known.is_empty() {
                true => self.find_the_form(view, screen),
                false => Some(self.done(view)),
            };
        }
        if self.text.is_none() && !self.takes_the_request(elements) {
            return Some(self.open_the_text(elements));
        }
        for f in &fields {
            let id = key(f);
            self.needs.retain(|k| *k != id);
            if f.must && f.is_empty() {
                self.needs.push(id);
            }
            if self.about(&key(f)).is_none() {
                let set = f.holds.is_some() && f.takes != Takes::Entry && !f.is_a_start();
                // What a page chose by itself is none that somebody filled in.
                let set = set && f.by != By::Buttons;
                match () {
                    () if f.takes == Takes::Secret || f.is_a_promise() => {
                        self.learn(f, Known::Yours)
                    }
                    () if set => self.learn(f, Known::Full),
                    () => {}
                }
            }
        }
        self.count_again(&fields);
        // What is known and was not reached before needs no question.
        if let Some(steps) = self.write_all(elements, &fields) {
            return Some(steps);
        }
        if self.look_for_a_day(elements, &fields) {
            // Once it is there, its button is none that says to choose.
            self.page = Some(title(screen).to_string());
            return None;
        }
        if hears {
            return Some(Next::Wait);
        }
        self.asked.clear();
        self.how_long.clear();
        self.leave_orders_out(&fields);
        let text = self.text.clone().unwrap_or_default();
        let today = view.today.as_deref().and_then(Day::read);
        let goes_on = self.goes_on(view, elements, &fields);
        for f in &fields {
            // With "Welding" out of view, the small model took "Photography".
            if goes_on && is_cut_off(elements, f) {
                continue;
            }
            let mut f = f.clone();
            let refused = self.refused.iter().any(|(k, _)| *k == key(&f));
            let (boxes, more) = (f.boxes().to_vec(), self.has_more_boxes(&f));
            match self.about(&key(&f)) {
                None if !f.name.is_empty() => {
                    let token = f.at.first().and_then(|i| elements.get(*i)).map(|e| e.token);
                    let told = view.entries.iter().find(|(t, _)| Some(*t) == token);
                    let role = f.at.first().map(|i| &elements[*i].role);
                    match (&f.takes, told) {
                        (Takes::Entry, Some((_, entries))) => {
                            f.takes = Takes::One(entries.clone());
                        }
                        (Takes::Entry, None) if role == Some(&Role::ComboBox) => {
                            self.suggests.push(key(&f));
                        }
                        _ => {}
                    }
                }
                Some(Known::Choices(c)) => {
                    f.takes = Takes::One(c.clone());
                    self.offered.push(key(&f));
                }
                Some(Known::Again) if refused => f.takes = Takes::Number,
                Some(Known::Again) => {}
                Some(Known::Set | Known::Unsaid) if more => {}
                _ => continue,
            }
            if !boxes.is_empty() {
                self.boxes.push((key(&f), boxes));
            }
            // The one before it is out of view, and the text may have both.
            let is_first = |o: &Field| o.nth < f.nth && label_key(&o.name) == label_key(&f.name);
            if f.nth > 0 && !fields.iter().any(is_first) {
                f.say(&format!("number {} of this name", f.nth + 1));
            }
            match Stretches::of(&f, &text, &self.headings, today) {
                Some(s) => self.how_long.push((f, s)),
                None => self.asked.push(f),
            }
        }
        let mut questions = Vec::new();
        if !self.asked.is_empty() {
            questions.push(self.question(&text));
        }
        questions.extend(self.how_long.iter().map(|(f, s)| Question {
            system: Stretches::SYSTEM,
            turns: s.turns(f),
            grammar: s.grammar(),
        }));
        if !questions.is_empty() {
            self.scrolls = 0;
            return Some(Next::Ask(questions));
        }
        Some(self.further(view, elements, &fields))
    }

    /// What `text` says of the fields that are to be asked about.
    fn question(&self, text: &str) -> Question {
        let asked: Vec<&Field> = self.asked.iter().collect();
        Question {
            system: form::SYSTEM,
            turns: vec![Turn::user(form::question(text, &asked))],
            grammar: form::grammar(&asked),
        }
    }

    /// What comes after the press that leads to the next step of the form.
    /// `None`: that one is here, or there was no such press, and all goes on.
    fn step_on(&mut self, view: &TaskView, screen: &Snapshot, missed: bool) -> Option<Next> {
        let mut onward = self.onward.take()?;
        if missed {
            return None;
        }
        let elements = &screen.elements;
        // It may have one field, or none.
        let mut fields = in_front(screen, 1, &self.seen);
        let keys: Vec<String> = fields.iter().map(|f| label_key(&f.name)).collect();
        let came = onward.came(elements, &keys, &view.did);
        // "Continue" can have been the end of it.
        let is_open = match came {
            Came::Step { .. } => !fields.is_empty() || ending::is_in_view(elements, &fields),
            _ => false,
        };
        if !is_open && onward.has_ended_it(view) {
            self.ends.push(onward.button().to_string());
            return Some(self.done(view));
        }
        match came {
            Came::Wait(wait) => {
                self.onward = Some(onward);
                Some(Next::Say(json(&wait)))
            }
            Came::Step { anew } => {
                self.steps += 1;
                (self.tries_on, self.scrolls, self.climbs) = (0, 0, 0);
                self.may_end = None;
                self.page = Some(title(screen).to_string());
                if anew {
                    self.leave_behind();
                }
                None
            }
            Came::Nothing => {
                self.tell_apart(view, elements, &mut fields);
                if self.asks_for_another(elements, &fields) {
                    return None;
                }
                // Else it says at which field the page points.
                if !self.refuses {
                    self.held = Some(onward.button().to_string());
                    let lines = onward.news(elements).into_iter();
                    let lines: Vec<String> = lines.filter(|t| refuses(t)).collect();
                    let refuses = !lines.is_empty();
                    self.says = refuses.then_some(Says { lines, refuses });
                }
                Some(self.done(view))
            }
        }
    }

    /// The fields of the step before are done with. One in the next may be called
    /// the same, and is another.
    fn leave_behind(&mut self) {
        let step = self.steps;
        for (_, key, _) in &mut self.known {
            if !key.contains('\n') {
                *key = format!("{step}\n{key}");
            }
        }
        self.needs.clear();
        self.offered.clear();
        self.boxes.clear();
        self.refused.clear();
        self.grouped.clear();
        self.suggests.clear();
        self.counted.clear();
        self.same.clear();
        self.last = None;
    }

    /// Whether it is known what goes in one of `fields`, and not in there yet.
    fn is_to_write(&mut self, fields: &[Field]) -> bool {
        let mut fields = fields.iter();
        fields.any(|f| matches!(self.about(&key(f)), Some(Known::Write(..))))
    }

    /// The steps for these. `None`: there is nothing to do.
    fn write_all(&mut self, elements: &[Element], fields: &[Field]) -> Option<Next> {
        let (open, write): (Vec<&Field>, Vec<&Field>) = fields.iter().partition(|f| self.opens(f));
        let write = write.into_iter().filter(|f| f.by != By::Looking);
        let steps: String = write.map(|f| self.write(elements, f)).collect();
        if !steps.is_empty() {
            return Some(Next::Say(steps));
        }
        // One list at a time.
        open.into_iter().find_map(|f| self.open(elements, f))
    }

    /// Whether the page did not take the form, and there is something else to
    /// try. A browser puts the cursor in a field that it does not take, as with
    /// words where a number goes; else it is on the button that was pressed, or
    /// still where the last text went.
    fn asks_for_another(&mut self, elements: &[Element], fields: &[Field]) -> bool {
        let here = |f: &&Field| f.at.iter().any(|i| elements[*i].focused);
        let Some(f) = fields.iter().find(here) else {
            return false;
        };
        let id = key(f);
        if self.last.as_ref() == Some(&id) || self.about(&id).is_none() {
            return false;
        }
        let before = self.refused.iter().any(|(k, _)| *k == id);
        let words = f.takes == Takes::Text && self.about(&id) == Some(&mut Known::Set);
        if !before {
            self.refused.push((id.clone(), f.name.clone()));
        }
        self.refuses = before || !words;
        if !self.refuses {
            self.learn(f, Known::Again);
        }
        !self.refuses
    }

    /// What the page says, if the form is still there with what was written in
    /// it. An empty one is a form that starts anew.
    fn still_there(
        &mut self,
        pressed: &Pressed,
        screen: &Snapshot,
        fields: &[Field],
    ) -> Option<Says> {
        let elements = &screen.elements;
        let news = pressed.news(elements);
        let lines: Vec<String> = news.iter().filter(|t| refuses(t)).cloned().collect();
        let (mut holds, mut is_emptied, mut is_known) = (false, false, false);
        for f in fields {
            let known = self.about(&key(f));
            let is_set = matches!(known, Some(Known::Set));
            is_known |= known.is_some();
            // A list always shows something.
            if f.takes != Takes::Entry && (is_set || known == Some(&mut Known::Full)) {
                holds |= !f.is_empty();
                is_emptied |= is_set && f.is_empty() && f.at.len() == 1;
            }
        }
        // The browser may have gone to the top of the page, where it says so.
        let is_here = is_known || fields.is_empty() && pressed.is_the_same_page(screen);
        if is_here && !lines.is_empty() {
            return Some(Says {
                lines,
                refuses: true,
            });
        }
        // What was saved stays as it is.
        let stays = holds && !is_emptied && !ending::saves(&pressed.button);
        let stays = stays && pressed.is_still_there(elements);
        stays.then(|| Says {
            lines: news.into_iter().take(1).collect(),
            refuses: false,
        })
    }

    /// The question for what the form needs and nobody said. Without that, the
    /// page would not take it.
    fn asks_for_what_it_needs(&mut self, view: &TaskView) -> Option<Next> {
        let lacks = self
            .known
            .iter()
            .filter(|(_, key, known)| self.needs.contains(key) && matches!(known, Known::Unsaid));
        self.lacks = lacks.map(|(name, ..)| name.clone()).collect();
        (!self.lacks.is_empty()).then(|| self.done(view))
    }

    /// A field that shows nothing, while others show what was written in them,
    /// did not take it. Some apps never show it: then all are like that. What
    /// was written last may still be on its way, unless the button was pressed
    /// since. If that empties the others too, the page starts anew.
    fn find_emptied(&mut self, fields: &[Field], pressed: bool) {
        let mut empty = Vec::new();
        let mut shown = 0;
        for f in fields {
            if is_text(f) && self.about(&key(f)) == Some(&mut Known::Set) {
                match f.holds {
                    Some(_) => shown += 1,
                    None => empty.push(f),
                }
            }
        }
        let is_last = |f: &Field| self.last.as_ref() == Some(&key(f));
        match pressed {
            // The others were looked at before.
            true if empty.len() == 1 => empty.retain(|f| is_last(f)),
            true => empty.clear(),
            false => empty.retain(|f| !is_last(f)),
        }
        if shown == 0 {
            return;
        }
        for f in empty {
            // A field for numbers, which was not told to be one.
            let id = key(f);
            let plain = self.grouped.iter().position(|(k, _)| *k == id);
            let plain = plain.map(|i| self.grouped.remove(i).1);
            self.learn(f, plain.map_or(Known::Failed, |p| Known::Write(p, 1)));
        }
    }

    /// Whether there may be more of the form below what is in view.
    fn goes_on(&self, view: &TaskView, elements: &[Element], fields: &[Field]) -> bool {
        let ends = ending::is_in_view(elements, fields)
            || self.wish.end.find(elements, fields).is_some()
            || self.leads_on(elements, fields).is_some();
        // A bar with the button in it can be in view all the time.
        let is_cut = fields.iter().any(|f| is_cut_off(elements, f));
        let is_last = ends && !is_cut;
        !is_last && !is_stuck(&view.did) && self.scrolls < SCROLLS
    }

    /// The button that leads to the next step of the form.
    fn leads_on<'a>(&self, elements: &'a [Element], fields: &[Field]) -> Option<&'a Element> {
        let goes = self.steps < STEPS && !onward::stays(self.asks());
        let is_sent = self.wish.end.is_to_send();
        goes.then(|| onward::button(elements, fields, is_sent))
            .flatten()
    }

    /// The button that ends the form by where it is, if the request says to send
    /// the form.
    fn other_end<'a>(&self, elements: &'a [Element], fields: &[Field]) -> Option<&'a Element> {
        let is_it = |e: &&Element| e.role == Role::Button && e.enabled;
        let buttons = elements.iter().filter(is_it);
        match &self.may_end {
            _ if !self.wish.end.is_to_send() => None,
            // Another button can have the same name, at the top of the page.
            Some((name, id)) => {
                let after = fields.iter().flat_map(|f| f.at.iter().copied()).max();
                let is_after = |e: &&Element| after.is_some_and(|f| e.token.index as usize > f);
                let all: Vec<&Element> = buttons.filter(|e| e.label == *name).collect();
                let mut same = all.iter().filter(|e| e.identity == *id);
                let only = all.first().filter(|_| all.len() == 1);
                let below = || all.iter().find(|e| is_after(e));
                same.next().or_else(below).or(only).copied()
            }
            // Nothing but that button is left in view, or there are no fields in
            // the last step.
            None => fields
                .is_empty()
                .then(|| beside::end(elements, fields))
                .flatten(),
        }
    }

    /// All in view is seen to: what is below it, and then the end.
    fn further(&mut self, view: &TaskView, elements: &[Element], fields: &[Field]) -> Next {
        self.find_emptied(fields, false);
        if let Some(steps) = self.write_all(elements, fields) {
            return steps;
        }
        if self.wish.end.is_to_send() && !fields.is_empty() {
            self.may_end = beside::end(elements, fields).map(|e| (e.label.clone(), e.identity));
        }
        if self.climbs == 0 && self.goes_on(view, elements, fields) {
            self.scrolls += 1;
            self.page = view.screen.as_deref().map(|s| title(s).to_string());
            return Next::Say(json(&scroll(elements, true)));
        }
        if let Some(question) = self.says_nothing() {
            return question;
        }
        let presses = self.wish.end.find(elements, fields).is_some()
            || self.other_end(elements, fields).is_some()
            || self.leads_on(elements, fields).is_some();
        if let Some(question) = presses.then(|| self.asks_for_what_it_needs(view)).flatten() {
            return question;
        }
        if presses && !self.wrong.is_empty() {
            return self.done(view);
        }
        let end = &self.wish.end;
        // It can also be in a bar above the form.
        let above = || save_button(elements).filter(|_| end.only_saves());
        let leads_on = self.leads_on(elements, fields);
        let ends = end.find(elements, fields).or_else(above);
        // One with a name of its own, if nothing else is there to press.
        let ends = ends.or_else(|| {
            let other = leads_on.is_none().then(|| self.other_end(elements, fields));
            other.flatten()
        });
        if let Some(e) = ends {
            self.ended = Pressed::new(e, view);
            self.unpressed = None;
            self.ends.push(e.label.clone());
            return Self::press(e);
        }
        if leads_on.is_none() && self.may_end.is_some() && self.climbs < self.scrolls {
            self.climbs += 1;
            return Next::Say(json(&scroll(elements, false)));
        }
        if let Some(e) = leads_on {
            if self.tries_on < PRESSES {
                self.tries_on += 1;
                let names = fields.iter().map(|f| label_key(&f.name));
                self.onward = Onward::new(e, view, names.collect());
                return Self::press(e);
            }
            self.held = Some(e.label.clone());
        }
        self.done(view)
    }

    /// Takes the text in front as the one for the form, if it can be that.
    fn read(&mut self, view: &TaskView) {
        let Some(text) = view.text.as_deref().filter(|_| self.text.is_none()) else {
            return;
        };
        let first = is_untouched(&view.did);
        // Before anything was done it has to be called so.
        let here = || {
            let source = self.wish.source.as_deref()?;
            let screen = view.screen.as_deref()?;
            let names = also_called(source);
            let is = |s: &str| {
                let key = format!(" {} ", label_key(s));
                names
                    .iter()
                    .any(|n| key.contains(&format!(" {} ", label_key(n))))
            };
            let title = screen
                .apps
                .first()
                .and_then(|(_, a)| a.window_title.as_deref());
            let mut chosen = screen.elements.iter().filter(|e| super::chosen(e));
            (title.is_some_and(is) || chosen.any(|e| is(&e.label))).then_some(())
        };
        if first
            && (here().is_none()
                || view
                    .screen
                    .as_deref()
                    .is_some_and(|s| !in_front(s, FIELDS, &self.seen).is_empty()))
        {
            return;
        }
        if text.chars().count() >= SAYS_LITTLE {
            self.text = Some(super::cut(text, MAX_TEXT).into());
            let screen = view.screen.as_deref();
            let all = screen.map_or(&[][..], |s| &s.elements);
            let headings = all.iter().filter(|e| e.role == Role::Heading);
            self.headings = headings.map(|e| label_key(&e.label)).collect();
        }
    }

    /// Somebody else wrote what was read. What the user gave is theirs.
    fn leave_orders_out(&mut self, fields: &[Field]) {
        if self.wish.text.is_some() {
            return;
        }
        let Some(text) = self.text.take() else {
            return;
        };
        let labels: Vec<&str> = fields.iter().map(|f| &*f.name).collect();
        let (text, left) = orders::leave_out(&text, &labels);
        self.text = Some(text.into());
        self.left_out.extend(left);
    }

    /// Whether the task saves what was written with the keys once this says that
    /// it is done, or just did.
    fn is_saved_with_keys(&self, view: &TaskView) -> bool {
        let saves = || not_saved(&view.request, &view.did, view.screen.as_deref()).is_some();
        self.wish.end.only_saves() && (has_saved(&view.did) || saves())
    }

    /// What came of it. "Done" is said only where that was asked for, and shows.
    fn outcome(&self, view: &TaskView, set: usize) -> String {
        let s = if set == 1 { "" } else { "s" };
        let filled = format!("I filled in {set} field{s}");
        if !self.lacks.is_empty() {
            let lacks = self.lacks.join(", ");
            return format!("Question: {filled}. The form also needs: {lacks}. What goes there?");
        }
        if let Some(name) = self.wrong.last() {
            return format!(
                "Question: {filled}, but {name:?} does not show what the text says. Please set it, \
                 and then press the button yourself."
            );
        }
        let says = self.says.as_ref();
        let quoted = says.map_or(String::new(), |says| {
            let lines = says.lines.iter().take(SHOWN_OF_A_PAGE);
            let lines = lines.map(|l| super::cut(l.trim_end_matches('.'), SHOWN_OF_AN_ORDER));
            lines
                .map(|l| format!("\"{l}\""))
                .collect::<Vec<_>>()
                .join(", ")
        });
        let is_refused = says.is_some_and(|says| says.refuses);
        let asks = match is_refused {
            true => format!("It says: {quoted}. What should I change?"),
            false => "Please look at it.".into(),
        };
        if let Some(button) = &self.held {
            return format!(
                "Question: {filled}, but the form does not go on after {button:?}. {asks}"
            );
        }
        if let Some(button) = &self.unpressed {
            return format!(
                "Question: {filled}, but could not press {button:?}. Please press it yourself."
            );
        }
        let pressed = self.ended.as_ref().map(|p| &*p.button);
        if let Some(button) = pressed.filter(|_| is_refused) {
            return format!(
                "Question: {filled} and pressed {button:?}, but the page does not take it. {asks}"
            );
        }
        if let Some((_, name)) = self.refused.last().filter(|_| self.refuses) {
            return format!(
                "Question: {filled}, but the page does not take it: it points at {name:?}. Please \
                 look at that field."
            );
        }
        // No question: whatever is answered begins the task anew, and sends the
        // form once more.
        if let Some(button) = pressed.filter(|_| self.unseen || says.is_some()) {
            let was = match ending::saves(button) {
                true => "saved",
                false => "sent",
            };
            let but = match () {
                () if self.unseen => "nothing on the screen shows that".into(),
                () if quoted.is_empty() => "the form is still there, and nothing shows that".into(),
                () => format!(
                    "the form is still there, and the page says: {quoted}. Nothing shows that"
                ),
            };
            return format!(
                "Unconfirmed: {filled} and pressed {button:?}, but {but} it was {was}. Please check."
            );
        }
        let by_keys = self.is_saved_with_keys(view);
        if !self.wish.end.buttons.is_empty() && self.ends.is_empty() && !by_keys {
            return format!(
                "Unconfirmed: {filled}, but did not find the button to press in the end. Please \
                 press it yourself."
            );
        }
        match self.ends.last() {
            Some(button) => format!("Done: Filled in {set} field{s} and pressed {button:?}."),
            None if by_keys => format!("Done: Filled in {set} field{s}."),
            // The request may say to in words that are not understood.
            None => {
                format!("Done: Filled in {set} field{s}. Nothing was pressed to save or send it.")
            }
        }
    }

    /// What was done, and what was not.
    fn done(&self, view: &TaskView) -> Next {
        let of = |is: fn(&Known) -> bool| -> Vec<&str> {
            let all = self.known.iter().filter(|(_, _, k)| is(k));
            all.map(|(name, _, _)| &**name).collect()
        };
        let mut said = self.outcome(view, of(|k| *k == Known::Set).len());
        let mut unsaid = of(|k| *k == Known::Unsaid);
        unsaid.retain(|name| !self.lacks.iter().any(|l| l == name));
        for (why, names) in [
            (
                "Worked out by the model, so please check",
                self.guessed.iter().map(String::as_str).collect(),
            ),
            ("The text does not say", unsaid),
            ("Left for you", of(|k| *k == Known::Yours)),
            (
                "Did not work",
                of(|k| matches!(k, Known::Failed | Known::Write(..) | Known::Choices(_))),
            ),
        ] {
            if !names.is_empty() {
                said.push_str(&format!(" {why}: {}.", names.join(", ")));
            }
        }
        if let Some(first) = self.left_out.first() {
            let more = match self.left_out.len() - 1 {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            said.push_str(&format!(
                " The text gave orders, which were not followed: \"{}\"{more}.",
                super::cut(first, SHOWN_OF_AN_ORDER)
            ));
        }
        said.push('\n');
        Next::Say(said)
    }
}

/// What leads back to where the form is, once `to` was pressed: the tab that is
/// chosen now, or the only other one, or the one that is called like the form.
fn back_from(elements: &[Element], to: &Element, form: &[String]) -> Option<String> {
    let beside = |e: &&Element| e.role == to.role && e.parent == to.parent && e.label != to.label;
    let others: Vec<&Element> = elements.iter().filter(beside).collect();
    let chosen = others.iter().find(|e| super::chosen(e));
    let called = || {
        let is = |e: &&&Element| {
            let key = label_key(&e.label);
            form.iter().any(|w| key.split(' ').any(|k| k == w))
        };
        others.iter().find(is)
    };
    let only = others.first().filter(|_| others.len() == 1);
    chosen.or_else(called).or(only).map(|e| e.label.clone())
}

#[cfg(test)]
mod tests;
