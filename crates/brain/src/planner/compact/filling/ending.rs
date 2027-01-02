//! What a request says of the button that ends a form.
//!
//! The word alone is no order: "but do not submit it" and "I will check it and
//! submit it" say the opposite, and what is sent cannot be taken back. So a form
//! is sent only if the request says so in plain words. Nothing before them may
//! sound like waiting, and what comes after them has to be understood: "on
//! Friday" is not now. Else the button is left alone, and the user is told.
//! Less is asked of saving, which sends nothing.

use std::cmp::Reverse;
use std::iter::once;

use deskmage_core::firewall;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role};

use super::beside::{is_of_a_code, is_part_of, theirs};
use super::{Field, after};
use crate::task::order_to_save;
use crate::unsent::letter;

/// What the button that saves a form starts with.
const SAVE: &[&str] = &["save"];
/// And the one that sends it, the likeliest first.
const SUBMIT: &[&str] = &["submit", "send", "apply", "register", "sign up"];
/// One that has any other name.
const OTHER: &[&str] = &[];

/// A form, by any name, and what else is sent.
const FORM: &str = "it them this that all everything form application questionnaire registration \
                    survey claim enrolment request draft changes answers entries message inquiry \
                    enquiry feedback order booking";
/// What is understood around an order, apart from those.
const KNOWN: &str = "please thanks thank now right away straight immediately directly asap today \
                     anyway online when once after afterwards as soon well far much possible best \
                     you you're can are is it's that's everything's have done finished complete \
                     completed ready filled answered field fields question questions the a of in \
                     out off on at end bottom last final next step page button by with pressing \
                     clicking submit yourself too also through filling";
/// What begins a time, or a condition.
const WHEN: &str = "when once after as until till before upon while on at in by if tomorrow \
                    tonight later next";
/// What takes back what was said before it, or adds a condition.
const AFTER_ALL: &str = "actually wait no nope not never nevermind don't sorry oh ah um uh well \
                         hmm hang stop pause hold scratch strike forget cancel correction oops or \
                         better maybe perhaps except although though however rather instead but \
                         just only unless until before ask me myself psych kidding joking \
                         tomorrow tonight later assuming provided providing given granted \
                         supposing";
/// When else it can be meant for.
const LATER: &str = "tomorrow tonight morning noon afternoon evening night midnight week weekend \
                     month monday tuesday wednesday thursday friday saturday sunday";
/// The hours of a day, for the same.
const HOURS: &str = "hour hours minute minutes am pm o'clock later sometime someday";
/// What one waits for before a form can be filled in. That is still now.
const LOADS: &str = "page pages site website tab browser window form app login loaded loads load \
                     open opened ready you you're you've second seconds moment reading opening \
                     loading logging going scrolling clicking closing choosing filling";
/// What a form has a box for, with the word "register" or "sign up" beside it.
const BOXES: &str = "newsletter newsletters news updates mail mails email emails e-mail e-mails \
                     mailing sms texts alerts notifications reminders offers promotions discount \
                     coupon ads advertising marketing no none nothing";
/// Who else there is to look at a form.
const PEOPLE: &str = "boss wife husband partner manager lawyer accountant mother mom mum father \
                      dad parents friend colleague brother sister son daughter team supervisor \
                      teacher somebody someone everybody everyone nobody";
/// And what they do with it.
const LOOKS: &str = "check checks look looks see sees read reads review reviews verify confirm \
                     confirms approve approves proofread sign signs decide decides agree \
                     agrees";
/// How somebody came by a text.
const GOT: &str = "got wrote took sent made saved downloaded opened received attached gave copied \
                   pasted uploaded told";

/// What a request says of the end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct End {
    /// The buttons that it says to press. One of them is: the first that is
    /// there.
    pub buttons: Vec<Button>,
}

/// A button, as the request has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    /// What it is called, with what the request says after that. It can belong
    /// to it, as in "save and close".
    called: String,
    /// The part that does so for sure.
    name: String,
    /// What it starts with, if it is called something else.
    starts: &'static [&'static str],
}

impl End {
    /// `what` is all that `request` says after "fill in". It ends with what goes
    /// in the form, if that is `given`. The form is called `form`.
    pub fn read(request: &str, what: &str, given: &str, form: &[String]) -> End {
        // "… from this letter. Dear Ms Lee, please register for the course"
        let given = if given.is_empty() {
            letter(what)
        } else {
            given
        };
        let asks = what.strip_suffix(given).unwrap_or(what);
        let first = words(&request[..request.len() - what.len()]);
        let (mut asks, mut remark) = (words(asks), words(given));
        // "Fill in" stands right before it.
        if let Some(word) = asks.first_mut() {
            word.gap = Gap::None;
        }
        // "Submit it. But: not today"
        if let Some(word) = remark.first_mut() {
            word.gap = Gap::Part;
        }
        let colon = asks.len();
        asks.extend(remark.into_iter().take_while(|w| w.gap < Gap::Sentence));
        let is_sent = is_told(&first)
            && !is_put_off(&first)
            && ![&first, &asks]
                .into_iter()
                .any(|said| is_not_sent(said) || is_looked_at(said));
        let asks = Said {
            words: asks,
            form,
            colon: Some(colon),
        };
        let given = Said {
            words: words(given),
            form,
            colon: None,
        };
        let is_sent = is_sent && !is_taken_back(&given.words[given.last()..]);
        let mut buttons = asks.orders();
        buttons.extend(given.orders());
        buttons.retain(|b| is_sent || b.saves());
        // The task looks for the same words when it is done.
        buttons.extend(order_to_save(request).map(|_| Button::of(SAVE, SAVE[0])));
        buttons.sort_by_key(|b| [SUBMIT, SAVE, OTHER].iter().position(|s| *s == b.starts));
        End { buttons }
    }

    /// The button to press, below `fields`.
    pub fn find<'a>(&self, elements: &'a [Element], fields: &[Field]) -> Option<&'a Element> {
        self.buttons.iter().find_map(|b| b.find(elements, fields))
    }

    /// Whether it says to press what sends the form: not "Next".
    pub fn sends(&self) -> bool {
        const GOES_ON: &str = "next continue back previous";
        let goes_on = |b: &Button| b.name.split(' ').any(|w| is_in(w, GOES_ON));
        self.buttons.iter().any(|b| !b.saves() && !goes_on(b))
    }

    /// Whether it says to send the form, whatever the button for that is called:
    /// not "press Book now".
    pub fn is_to_send(&self) -> bool {
        self.buttons.iter().any(|b| b.starts == SUBMIT)
    }

    /// Whether it says to save the form, and to press nothing else.
    pub fn only_saves(&self) -> bool {
        !self.buttons.is_empty() && self.buttons.iter().all(Button::saves)
    }
}

impl Button {
    fn of(starts: &'static [&'static str], name: &str) -> Button {
        Button {
            called: String::new(),
            name: name.into(),
            starts,
        }
    }

    fn saves(&self) -> bool {
        self.starts == SAVE
    }

    /// Whether it is about sending the form, and nothing else: one can "apply
    /// for a job", too.
    fn is_to_send(&self) -> bool {
        self.starts == SUBMIT && SUBMIT[..2].iter().any(|w| starts_with(&self.name, w))
    }

    fn find<'a>(&self, elements: &'a [Element], fields: &[Field]) -> Option<&'a Element> {
        let is_called = |e: &&Element| starts_with(&self.called, &plain(&e.label));
        // With "Save and submit" there, "save it" is about another one.
        let fits = |e: &&Element| !(self.saves() && sends(&e.label));
        let named = below(elements, fields).filter(is_called);
        named.min_by_key(|e| Reverse(e.label.len())).or_else(|| {
            let mut words = once(&*self.name).chain(self.starts.iter().copied());
            words.find_map(|w| {
                let mut all = below(elements, fields).filter(fits);
                all.find(|e| starts_with(&plain(&e.label), w))
            })
        })
    }
}

/// Whether there is a button below `fields` that ends a form.
pub fn is_in_view(elements: &[Element], fields: &[Field]) -> bool {
    below(elements, fields).any(|e| ends(&e.label) || firewall::sends(&e.label))
}

/// Whether a button called `label` ends a form.
pub fn ends(label: &str) -> bool {
    let mut words = SAVE.iter().chain(SUBMIT);
    words.any(|w| starts_with(&plain(label), w))
}

/// Whether the button called `label` sends the form.
pub fn sends(label: &str) -> bool {
    after(label, SUBMIT).is_some()
}

/// Whether it saves the form, and does no more.
pub fn saves(label: &str) -> bool {
    starts_with(&plain(label), SAVE[0]) && !sends(label)
}

/// The buttons after `fields`, or else on the page, but for those that belong to
/// something beside the form.
fn below<'a>(elements: &'a [Element], fields: &[Field]) -> impl Iterator<Item = &'a Element> {
    let last = fields.iter().flat_map(|f| f.at.iter().copied()).max();
    let page = || elements.iter().position(|e| e.role == Role::WebArea);
    let after = last.or_else(page).unwrap_or(0)..elements.len();
    // "Show time picker Check-out time" is a part of a field.
    let is_its_own = |i: usize| fields.iter().any(|f| is_part_of(elements, i, f));
    let buttons = after.filter(move |i| elements[*i].role == Role::Button && !is_its_own(*i));
    let buttons = buttons.filter(|i| !is_of_a_code(elements, *i));
    let of_the_form = theirs(elements, fields);
    let theirs = buttons.filter(move |i| of_the_form[*i]);
    theirs.map(|i| &elements[i])
}

/// The key of a label, where "Save & close" is "Save and close".
fn plain(label: &str) -> String {
    label_key(&label.replace('&', " and "))
}

/// Whether the first words of `s` are `words`.
fn starts_with(s: &str, words: &str) -> bool {
    let rest = s.strip_prefix(words).filter(|_| !words.is_empty());
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Whether `word` is one of `words`, which have a space between them.
fn is_in(word: &str, words: &str) -> bool {
    !word.is_empty() && words.split(' ').any(|w| w == word)
}

/// What ends before a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    None,
    /// A part of a sentence.
    Part,
    Sentence,
}

struct Word {
    gap: Gap,
    /// In small letters, and written out.
    text: String,
    /// Whether a question ends with it.
    asks: bool,
}

/// The words of `said`, without what sounds like waiting and is none.
fn words(said: &str) -> Vec<Word> {
    let gap_in = |marks: &str| match marks {
        m if m.contains(['.', '!', '?']) => Gap::Sentence,
        m if m.contains([',', ';', ':', '(', ')', '-', '–', '—']) => Gap::Part,
        _ => Gap::None,
    };
    let mut all = Vec::new();
    for line in said.replace(['–', '—'], " — ").lines() {
        let mut gap = Gap::Sentence;
        for word in line.replace('&', " and ").split_whitespace() {
            let text = word.trim_matches(|c: char| !c.is_alphanumeric());
            let (before, behind) = word.split_once(text).unwrap_or_default();
            if text.is_empty() {
                gap = gap.max(gap_in(word));
                continue;
            }
            let text = text.to_lowercase().replace(['’', '‘', '´', '`'], "'");
            let text = match &*text {
                "n" => "and",
                "pls" | "plz" => "please",
                "thx" => "thanks",
                "dont" => "don't",
                "ill" => "i'll",
                "im" => "i'm",
                "u" => "you",
                "w/o" => "without",
                text => text,
            };
            all.push(Word {
                gap: gap.max(gap_in(before)),
                text: text.into(),
                asks: behind.contains('?'),
            });
            gap = gap_in(behind);
        }
    }
    let mut kept: Vec<Word> = Vec::new();
    let (mut at, mut gap) = (0, Gap::None);
    while at < all.len() {
        let count = aside(&all[at..]);
        gap = gap.max(all[at].gap);
        if count == 0 {
            let Word { text, asks, .. } = &mut all[at];
            kept.push(Word {
                gap: std::mem::replace(&mut gap, Gap::None),
                text: std::mem::take(text),
                asks: *asks,
            });
        }
        at += count.max(1);
    }
    kept
}

/// How many of the first words sound like waiting, and are none: "for me", "the
/// letter I got", "do not ask me first".
fn aside(words: &[Word]) -> usize {
    const WAITS: &str = "worry wait ask bother asking waiting coming checking confirming further \
                         delay close reload";
    // "No need to run it past me"
    const TELLS: &str = "run show tell call";
    let end = (1..words.len()).find(|i| words[*i].gap > Gap::None);
    let words = &words[..end.unwrap_or(words.len())];
    let text = |at: usize| words.get(at).map_or("", |w| &*w.text);
    // How many words the longest of `all` has that this starts with.
    let first = |all: &[&str]| {
        let is = |s: &&&str| s.split(' ').enumerate().all(|(i, w)| text(i) == w);
        let counts = all.iter().filter(is).map(|s| s.split(' ').count());
        counts.max().unwrap_or(0)
    };
    let same = first(&["for me", "for us", "on my behalf"]);
    if same > 0 {
        return same;
    }
    // "No questions", "no approval needed", but not "no approval yet"
    let is_asked = is_in(text(1), "question questions");
    if text(0) == "no" && (is_asked || is_in(text(1), "approval permission confirmation review")) {
        let is_needed = is_in(text(2), "needed necessary required asked");
        if is_needed || is_asked && words.len() == 2 {
            return 2 + usize::from(is_needed);
        }
    }
    if is_in(text(0), "i we he she they you") {
        let verb = 1 + usize::from(is_in(text(1), "just already"));
        let has = text(verb) == "have" && !is_in(text(verb + 1), "to it");
        // But "I told you to fill it in"
        let is_order = text(verb) == "told" && text(verb + 2) == "to";
        if has || is_in(text(verb), GOT) && !is_order {
            return verb + 1 + usize::from(text(verb + 1) == "me");
        }
    }
    if text(0).ends_with("'ve") && text(1) != "to" {
        return 1;
    }
    let need = first(&[
        "no need to",
        "i don't need to",
        "i don't have to",
        "you don't have to",
    ]);
    let not = need.max(first(&["do not", "don't", "without"]));
    // "Do not leave the page", but not "leave no field empty".
    let stays = text(not) == "leave" && is_in(text(not + 2), "page tab site window");
    let needs_none = || is_in(text(not), LOOKS) || is_in(text(not), TELLS);
    let is = is_in(text(not), WAITS) || stays || need > 0 && needs_none();
    if not == 0 || !is {
        return 0;
    }
    let ends = |at: &usize| is_in(text(*at), "and then just but");
    let end = (not + 1..words.len()).find(ends).unwrap_or(words.len());
    // "Do not close it before I have looked"
    let waits = (not + 1..end).any(|at| is_in(text(at), "before until till unless if"));
    if waits { 0 } else { end }
}

/// Whether `said` speaks of not sending a form, or of what comes before that:
/// "without submitting it".
fn is_not_sent(said: &[Word]) -> bool {
    const SENDS: &str = "submit submitting submitted submission send sending sent";
    const NOT: &str = "not don't never no nor nothing nobody without before";
    const SKIPS: &str = "ignore ignoring skip skipping drop dropping omit omitting avoid avoiding \
                         stop minus";
    let is_sending = |at: &usize| is_in(&said[*at].text, SENDS);
    (0..said.len()).filter(is_sending).any(|at| {
        let mut before = Vec::new();
        for i in (1..=at).rev().take(5) {
            if said[i].gap > Gap::None {
                break;
            }
            // "Skip what you do not know and submit it"
            let is_of_a_field = is_in(&said[i].text, "know say mention answer contain")
                && is_in(&said[i + 1].text, "and then");
            if is_of_a_field {
                break;
            }
            before.push(&*said[i - 1].text);
        }
        // "Ignore the submit part"
        let mut others = before.iter().filter(|w| !is_in(w, "the that this any"));
        let is_skipped = others.next().is_some_and(|w| is_in(w, SKIPS));
        // "Do not forget to submit it"
        let is = |words| before.iter().any(|w| is_in(w, words));
        is_skipped || is(NOT) && !is("forget")
    })
}

/// Whether `said`, the last sentence of what goes in the form, says not to send it
/// after all: "No, do not submit it". "Do not send me a catalogue" is for whoever
/// reads the form.
fn is_taken_back(said: &[Word]) -> bool {
    let is_all = |at: usize| {
        let next = said.get(at + 1).filter(|w| w.gap == Gap::None);
        next.is_none_or(|w| is_in(&w.text, "it this that them the anything yet now"))
    };
    let mut sends = (0..said.len()).filter(|at| is_in(&said[*at].text, "submit send"));
    is_not_sent(said) && sends.all(is_all)
}

/// Whether the word at `at` is about a stay, and looks at nothing: "I'm checking
/// out on Friday", "check in at 3 pm". Not so with "check in on it", or "check out
/// the form".
fn is_of_a_stay(said: &[Word], at: usize) -> bool {
    let text = |at: usize| said.get(at).map_or("", |w| &*w.text);
    let ends = |at: usize| said.get(at).is_none_or(|w| w.gap > Gap::None);
    let is_when = |at: usize| {
        let is = is_time(text(at)) || is_number(text(at)) || is_in(text(at), "the early late");
        is && !ends(at)
    };
    is_in(text(at), "check checks")
        && is_in(text(at + 1), "in out")
        && (ends(at + 2)
            || is_when(at + 2)
            || is_in(text(at + 2), "at on around about by from until till") && is_when(at + 3))
}

/// Whether somebody but the one who reads `said` is to look at the form.
fn is_looked_at(said: &[Word]) -> bool {
    let looks = |at: &usize| is_in(&said[*at].text, LOOKS) && !is_of_a_stay(said, *at);
    (0..said.len()).filter(looks).any(|at| {
        let from = (0..=at).rev().find(|i| said[*i].gap == Gap::Sentence);
        let mut before = (from.unwrap_or(0)..at).rev();
        let who = before.find(|i| said[*i].text == "you" || is_somebody(said, *i));
        who.is_some_and(|i| said[i].text != "you")
    })
}

/// Whether the one who reads `said` is told to do what it ends with: "fill in".
/// Not so with "Did you fill in", "how to fill in", "I'll fill in", "never fill
/// in".
fn is_told(said: &[Word]) -> bool {
    const NOT: &str = "not never no nobody without cannot";
    // What may stand right before it, and says nothing.
    const ALSO: &str = "and then now just also first next simply quickly";
    // "I need to", "make sure to", "be so kind as to", "your task is to"
    const TO: &str = "need want like love have help ahead as sure free time try remember forget \
                      hesitate is please";
    // "She told me to"
    const TOLD: &str = "needs wants likes asks ask asked tells tell told trust expects expect";
    let text = |at: usize| said.get(at).map_or("", |w| &*w.text);
    let Some(verb) = said
        .iter()
        .rposition(|w| is_in(&w.text, "fill filling complete apply"))
    else {
        return true;
    };
    // "I have no time, so please fill in"
    let begins = |i: &usize| {
        let is_first = said[*i - 1].gap == Gap::Sentence;
        said[*i].gap > Gap::None || !is_first && is_in(text(*i - 1), "so but please")
    };
    let from = (1..=verb).rev().find(begins).unwrap_or(0);
    let has = |words| (from..verb).any(|i| is_in(text(i), words));
    let is_no = |i: usize| is_in(text(i), NOT) || text(i).ends_with("n't");
    // "Last week I asked you to"
    let is_past = |i: usize| {
        let next = text(i + 1);
        let is_last = text(i) == "last" && (is_time(next) || is_in(next, "time year"));
        is_last || is_in(text(i), "yesterday earlier ago")
    };
    // "Do not, for now, fill in"
    let sentence = (0..=verb).rev().find(|i| said[*i].gap == Gap::Sentence);
    let mut cut = (sentence.unwrap_or(0)..from).filter(|i| said[*i + 1].gap > Gap::None);
    if has("how why who whether")
        || (from..verb).any(is_past)
        || (from..verb).any(is_no) && !has("forget hesitate")
        || cut.any(|i| is_in(text(i), "not don't never"))
    {
        return false;
    }
    let said_last = (from..verb).rev().find(|i| !is_in(text(*i), ALSO));
    let Some(last) = said_last else {
        return true;
    };
    let before = |at: usize| if at > from { text(at - 1) } else { "" };
    let is_told = match text(last) {
        "to" => {
            let whom = is_in(before(last), "you me us");
            let head = before(last - usize::from(whom));
            // "Use my notes to"
            let uses = |i: usize| {
                is_in(text(i), "use take open read")
                    && (i == from || is_in(before(i), "you and then please now just"))
            };
            is_in(head, TO) || whom && is_in(head, TOLD) || (from..last).any(uses)
        }
        "can" | "could" | "may" | "should" | "must" | "will" => before(last) == "you",
        "would" | "might" | "shall" => false,
        _ => true,
    };
    let is_who = |i: &usize| text(*i) == "you" || is_somebody(said, *i);
    is_told
        && (from..verb)
            .rev()
            .find(is_who)
            .is_none_or(|i| match text(i) {
                "you" => {
                    let asks = "can could would will want need like have help mind thank";
                    i == from || is_in(before(i), asks) || is_in(before(i), TOLD)
                }
                "me" => !is_in(before(i), "let remind watch have"),
                // "I need to"
                w if w.starts_with('i') || w.starts_with("we") => {
                    (i + 1..verb).any(|n| is_in(text(n), "need want like love have must"))
                }
                _ => false,
            })
}

/// Whether all of it is meant for later, or for some case, as `said` tells up to
/// "fill in": "Tomorrow at 9, fill in". Not so with "by Friday": now is before
/// that.
fn is_put_off(said: &[Word]) -> bool {
    // "On page 2"
    const PLACES: &str = "page pages step steps part parts section sections question questions \
                          field fields tab";
    let starts = |i: &usize| said[*i].gap == Gap::Sentence;
    (0..said.len()).any(|at| {
        let word = &*said[at].text;
        let begins = said[at].gap > Gap::None
            || at > 0 && is_in(&said[at - 1].text, "and then so but please");
        let from = (0..=at).rev().find(starts).unwrap_or(0);
        let next = (at + 1..said.len()).find(starts);
        // What another sentence says is only told: "On Friday I have to go."
        let waits = said[from..next.unwrap_or(at + 1)]
            .iter()
            .any(|w| w.text == "wait");
        let counts = next.is_none() || waits;
        let rest = (at + 1..said.len()).take_while(|i| said[*i].gap == Gap::None);
        let has = |is: &dyn Fn(usize) -> bool| rest.clone().any(is);
        let has_one_of = |words| has(&|i| is_in(&said[i].text, words));
        let is_dated = || {
            let has_a_number = has(&|i| is_number(&said[i].text)) && !has_one_of(PLACES);
            has(&|i| is_time(&said[i].text)) || has_a_number
        };
        // For somebody, or for what no page does by itself.
        let waits_for = || is_dated() || has(&|i| is_somebody(said, i)) || !has_one_of(LOADS);
        counts
            && match word {
                "if" | "unless" => true,
                "provided" | "assuming" => begins,
                // "Not before 9"
                "before" => at > 0 && said[at - 1].text == "not",
                "until" | "till" => waits_for(),
                "when" | "once" | "after" | "upon" | "wait" => begins && waits_for(),
                "as" => begins && has_one_of("soon long") && waits_for(),
                "on" | "at" | "in" | "this" | "next" | "first" | "every" | "each" => {
                    begins && is_dated()
                }
                _ => begins && is_time(word),
            }
    })
}

/// Whether `word` is about a day or an hour.
fn is_time(word: &str) -> bool {
    is_in(word, LATER) || is_in(word, HOURS)
}

fn is_number(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_digit())
}

/// Whether the word at `at` is about the user or somebody else, as the one who
/// does something: not "from my wife".
fn is_somebody(said: &[Word], at: usize) -> bool {
    let word = &*said[at].text;
    let before = |n: usize| at.checked_sub(n).map_or("", |at| &*said[at].text);
    let own = usize::from(is_in(before(1), "my our the a his her their"));
    let who = word.split('\'').next().unwrap_or_default();
    is_in(who, "i we he she they me")
        || is_in(word, PEOPLE) && !is_in(before(1 + own), "from for about of")
}

/// Some of what the user said.
struct Said<'a> {
    words: Vec<Word>,
    /// What the form is called.
    form: &'a [String],
    /// Where a colon is, or the end. `None`: this comes after one, and goes in
    /// the form. It can be a letter that asks the user to send something.
    colon: Option<usize>,
}

impl Said<'_> {
    /// The word at `at`, or none.
    fn text(&self, at: usize) -> &str {
        self.words.get(at).map_or("", |w| &w.text)
    }

    /// The one before it.
    fn before(&self, at: usize) -> &str {
        at.checked_sub(1).map_or("", |at| self.text(at))
    }

    fn gap(&self, at: usize) -> Gap {
        self.words.get(at).map_or(Gap::Sentence, |w| w.gap)
    }

    /// Where the sentence begins that the word at `at` is in.
    fn sentence(&self, at: usize) -> usize {
        let begins = |i: &usize| self.gap(*i) == Gap::Sentence;
        (0..=at).rev().find(begins).unwrap_or(0)
    }

    /// Whether `word` is about the form.
    fn is_form(&self, word: &str) -> bool {
        is_in(word, FORM) || self.form.iter().any(|f| f == word)
    }

    fn is_known(&self, word: &str) -> bool {
        is_in(word, KNOWN) || self.is_form(word)
    }

    /// The buttons that this says to press.
    fn orders(&self) -> Vec<Button> {
        let mut at = if self.colon.is_some() { 0 } else { self.last() };
        let mut orders = Vec::new();
        let mut is_sent = true;
        while at < self.words.len() {
            let Some((button, end)) = self.spoken_of(at) else {
                at += 1;
                continue;
            };
            let order = self.order(at, end, &button);
            // "Submit it. I mean, I will submit it."
            is_sent &= order.is_some() || !button.is_to_send() || self.is_past(at);
            // What comes after a colon goes in the form.
            if order.is_some() && self.colon.is_none_or(|colon| at < colon) {
                orders.push(button);
            }
            at = order.unwrap_or(end).max(at + 1);
        }
        orders.retain(|b| is_sent || b.starts != SUBMIT);
        orders
    }

    /// Where the last sentence begins, but for a "Thanks!".
    fn last(&self) -> usize {
        let mut end = self.words.len();
        while end > 0 {
            let from = self.sentence(end - 1);
            if !(from..end).all(|i| self.is_known(self.text(i))) || from == 0 {
                return from;
            }
            end = from;
        }
        0
    }

    /// "After you submit it"
    fn is_past(&self, at: usize) -> bool {
        self.before(at) == "you" && at > 1 && is_in(self.before(at - 1), "after once when")
    }

    /// The button that the words from `at` on are about, and where they end:
    /// "press the Submit button", "submit it". Whether that is an order is
    /// another matter.
    fn spoken_of(&self, at: usize) -> Option<(Button, usize)> {
        const PRESS: &str = "press click hit tap push";
        // Of other things, too: "choose Norway".
        const CHOOSE: &str = "choose select use";
        // "The green button that says"
        const NO_NAME: &str = "on the button called named labelled marked that says big blue \
                               green red final last";
        // What comes after a name.
        const ENDS: &str = "button when once if after at as on in by and then so because for to";
        const OWN: &str = "the my whole completed finished";
        // What goes on without saying what.
        const GOES_ON: &str = "and then when once after afterwards as asap at by for immediately \
                               in now off please right so straight to today using with";
        let goes_on = |at: usize| at < self.words.len() && self.gap(at) == Gap::None;
        let run = |at: usize, is: &dyn Fn(&str) -> bool| {
            let mut end = at;
            while goes_on(end) && is(self.text(end)) {
                end += 1;
            }
            end
        };
        // The word at `at` that a button starts with, and how many words that is.
        let word_at = |at: usize| {
            [SAVE, SUBMIT].into_iter().find_map(|starts| {
                let is = |w: &&&str| {
                    let mut parts = w.split(' ').enumerate();
                    parts.all(|(n, part)| self.text(at + n) == part && (n == 0 || goes_on(at + n)))
                };
                let word = *starts.iter().find(is)?;
                Some((starts, word, word.split(' ').count()))
            })
        };
        let verb = self.text(at);
        let presses = is_in(verb, PRESS);
        if presses || is_in(verb, CHOOSE) {
            let from = run(at + 1, &|w| is_in(w, NO_NAME));
            let end = run(from, &|w| !is_in(w, ENDS));
            let known = word_at(from).filter(|_| goes_on(from));
            let known = known.map(|(starts, _, count)| (starts, from + count));
            // "Push it through" is about none.
            let other = (presses && self.text(from) != "it").then_some((OTHER, end));
            let (starts, known_to) = known.or(other)?;
            let join = |end: usize| {
                let words: Vec<&str> = (from..end).map(|i| self.text(i)).collect();
                label_key(&words.join(" "))
            };
            let button = Button {
                called: join(run(from, &|_| true)),
                name: join(end),
                starts,
            };
            return Some((button, known_to));
        }
        let (starts, verb, count) = word_at(at)?;
        let next = at + count;
        let from = run(next, &|w| is_in(w, OWN));
        let end = run(from, &|w| self.is_form(w));
        // "Submit weekly reports" is what somebody does at work.
        if end == from && goes_on(from) && (from > next || !is_in(self.text(from), GOES_ON)) {
            return None;
        }
        // "Send it to Ana" is not about a button.
        if verb == "send" && goes_on(end) && is_in(self.text(end), "to back over by for") {
            return None;
        }
        // "Send code" is no name for "send it", if there is a "Submit" too.
        let name = if verb == "send" { SUBMIT[0] } else { verb };
        Some((Button::of(starts, name), end))
    }

    /// If the words from `at` to `end` are an order to press `button`, and to do
    /// so now: where that ends, with all that belongs to it.
    fn order(&self, at: usize, end: usize, button: &Button) -> Option<usize> {
        // "Do not, for now, save it"
        let hangs =
            |i: usize| is_in(self.text(i), "not don't never") && self.gap(i + 1) > Gap::None;
        if !self.begins(at) || (self.sentence(at)..at).any(hangs) {
            return None;
        }
        if button.saves() {
            return Some(end);
        }
        // Theirs comes last, and not just as "please submit it by Friday". And
        // a "press officer" is a job.
        let has_a_name = !button.called.is_empty() && button.starts != OTHER;
        let goes_in = self.colon.is_none();
        let is_theirs = match self.before(at) {
            _ if has_a_name => true,
            "then" => true,
            // "Come along and register", "Sign up now!" is what a flyer says.
            "and" => !goes_in || button.is_to_send() || self.gap(at - 1) > Gap::None,
            _ if button.is_to_send() => !goes_in || at > 0 && self.gap(at) == Gap::Sentence,
            _ => !goes_in && self.gap(at) < Gap::Sentence,
        };
        // "Please fill in the form and submit it" is from a letter.
        let is_in_a_letter = self.colon.is_none()
            && ((0..at).any(|i| self.text(i) == "fill")
                || (self.sentence(at)..at)
                    .any(|i| is_in(self.text(i), "complete return sign print")));
        // "Sign up for the newsletter" is about a box.
        let is_a_box = button.called.is_empty()
            && !button.is_to_send()
            && self.text(end) == "for"
            && self.has(end, BOXES);
        if !is_theirs || is_in_a_letter || is_a_box || self.is_held_back(at) {
            return None;
        }
        let to = self.understood(end)?;
        // "Submit it as a draft"
        if (end..to).any(|i| self.text(i) == "draft") {
            return None;
        }
        // "Submit? No.", "Submit: no"
        let is_asked = self.words[at..to].iter().any(|w| w.asks);
        let is_open = is_asked || self.colon == Some(end) && end < self.words.len();
        (!(is_open && self.gap(at) > Gap::None) && !self.is_undone(to)).then_some(to)
    }

    /// Whether an order can begin at `at`: after an "and", or where a part of a
    /// sentence begins.
    fn begins(&self, at: usize) -> bool {
        const BEFORE: &str = "and then but so also please just only now finally afterwards done \
                              finished complete ready";
        let two_before = at.checked_sub(1).map_or("", |at| self.before(at));
        match self.before(at) {
            _ if self.gap(at) > Gap::None => true,
            "to" => is_in(two_before, "sure remember forget"),
            "that" => two_before == "after",
            "you" => is_in(two_before, "can could would"),
            // "Then you can submit it", but not "so that you can"
            "can" | "may" if two_before == "you" => {
                let you = at - 2;
                self.gap(you) > Gap::None || is_in(self.before(you), "and then")
            }
            // "Do everything but submit it"
            "but" => !is_in(two_before, "everything anything all nothing"),
            word => is_in(word, BEFORE),
        }
    }

    /// Whether an order begins at `at` to leave something undone. "Do not tick
    /// Welding" is not seen to here, so the form may be wrong.
    fn rules_out(&self, at: usize) -> bool {
        let from = match self.text(at) {
            "not" if self.before(at) == "do" => at - 1,
            "don't" => at,
            _ => return false,
        };
        self.begins(from) && self.text(at + 1) != "forget"
    }

    /// Whether something sounds like waiting with the order at `order`.
    fn is_held_back(&self, order: usize) -> bool {
        // "Let me look first", but not "first name", or "first, then". And
        // "after my OK".
        let asks_first = |at: usize| match self.text(at) {
            "first" | "before" | "beforehand" => {
                self.gap(at + 1) > Gap::None && !is_in(self.text(at + 1), "then and")
            }
            w => is_in(w, "ok okay approve approved approval permission consent"),
        };
        let waits = |at: usize| match self.text(at) {
            "check" | "confirm" => self.text(at + 1) == "with",
            "get" => is_in(self.text(at + 1), "it this that them"),
            // "Leave it open", but not "leave it blank".
            "leave" => !self.has(at, "blank empty out"),
            w => is_in(w, "wait pause stop hold ask let show"),
        };
        // "I'll check it", "my wife will", "if all is there".
        let is_others = |at: usize| match self.text(at) {
            // "With the data provided"
            "provided" | "assuming" if self.gap(at) == Gap::None => self.text(at + 1) == "that",
            "if" | "unless" | "provided" | "assuming" => {
                !(at..order).any(|i| is_in(self.text(i), "leave skip tick put write"))
            }
            "to" => is_in(self.before(at), "has have got need needs want wants going"),
            w => is_in(w, "will must should shall") || is_somebody(&self.words, at),
        };
        // "On Friday, submit it"
        let is_later = |at: usize| {
            let begins = self.gap(at) > Gap::None || is_in(self.before(at), "and then but so");
            let end = (at + 1..order).find(|i| self.gap(*i) > Gap::None);
            let mut all = at..end.unwrap_or(order);
            // "In the field Salary"
            let is_place = || self.has(at, "field box section page tab");
            begins
                && is_in(self.text(at), WHEN)
                && self.text(at) != "if"
                && !is_place()
                && !all.all(|i| is_in(self.text(i), "and then") || self.is_known(self.text(i)))
        };
        // "Fill it in tomorrow and submit it", but not "for tomorrow"
        let is_for_later = |at: usize| {
            let goes_in = is_in(self.before(at), "for of from is on by until due");
            is_in(self.text(at), "tomorrow tonight") && !goes_in
        };
        let is_no = |at: usize| match self.text(at) {
            "not" => self.gap(at) > Gap::None,
            w => is_in(w, "never no nope nothing"),
        };
        let sentence = self.sentence(order);
        let one_before = self.sentence(sentence.saturating_sub(1));
        // "Friday, submit it", but not "for Friday, 7 pm, and submit it"
        let is_dated = || {
            const WITH: &str = "this next first thing early late one two three half a an the in at \
                                on by then";
            let begins = (sentence..order).rev().find(|i| self.gap(*i) > Gap::None);
            let part = || (begins.unwrap_or(sentence)..order).map(|i| self.text(i));
            part().any(is_time) && part().all(|w| is_time(w) || is_number(w) || is_in(w, WITH))
        };
        // What goes in the form is not about it.
        let (all, near) = match self.colon {
            Some(_) => (0, one_before),
            None => (one_before, sentence),
        };
        (all..self.words.len()).any(asks_first)
            || (all..order).any(|i| waits(i) || self.rules_out(i))
            || (near..order).any(|i| is_others(i) || is_for_later(i))
            || (sentence..order).any(|i| is_later(i) || is_no(i))
            || is_looked_at(&self.words[all..])
            || self.before(order) == "only"
            || is_dated()
    }

    /// Whether one of `words` comes in the same part of a sentence, after `at`.
    fn has(&self, at: usize, words: &str) -> bool {
        let mut rest = (at + 1..self.words.len()).take_while(|i| self.gap(*i) == Gap::None);
        rest.any(|i| is_in(self.text(i), words))
    }

    /// Where the end is of what belongs to an order and goes on at `at`, if all
    /// of it is understood: "… when all fields are filled in". A day, an hour or
    /// a condition is not seen to here.
    fn understood(&self, mut at: usize) -> Option<usize> {
        while at < self.words.len() {
            let w = self.text(at);
            let next = self.text(at + 1);
            match self.gap(at) {
                // "Submit it then" is not now.
                Gap::None if w == "then" && self.gap(at + 1) > Gap::None => return None,
                // "Press Register to send it", but not "send it to Ana".
                Gap::None if w == "to" && is_in(next, "submit send finish complete") => at += 2,
                Gap::None if w == "to" && !is_in(next, "the them") => return None,
                Gap::None if is_in(w, "and then so because for to") => break,
                Gap::Part if !is_in(w, WHEN) => break,
                Gap::Sentence => break,
                _ if !self.is_known(w) => return None,
                _ => at += 1,
            }
        }
        // "Submit it, first thing on Monday"
        let is_later = self.gap(at) > Gap::None && (at..at + 4).any(|i| is_in(self.text(i), LATER));
        (!is_later).then_some(at)
    }

    /// Whether something from `at` on takes an order back: "Actually, no."
    fn is_undone(&self, at: usize) -> bool {
        // "Please don't", "just not yet"
        let begins = |i: usize| {
            self.gap(i) > Gap::None || i > at && is_in(self.before(i), "please just oh well")
        };
        // "Submit it. When I say so."
        let is_condition = |i: usize| {
            let end = (i + 1..self.words.len()).find(|i| self.gap(*i) > Gap::None);
            let end = end.unwrap_or(self.words.len());
            self.gap(i) == Gap::Sentence
                && self.gap(end) == Gap::Sentence
                && !(i..end).all(|i| self.is_known(self.text(i)))
        };
        // "The other button, Submit, is for later"
        let is_a_name = self.gap(at) == Gap::Part
            && is_in(self.text(at), "is isn't was stays remains comes belongs");
        // "Submit it and you're fired"
        let is_a_threat = || {
            let who = self.text(at + 1).split('\'').next().unwrap_or_default();
            self.text(at) == "and"
                && is_in(who, "i you we he she they it")
                && !self.has(at, "done finished good set ready fine")
        };
        // "I'll do that"
        let does_it = |i: usize| {
            let mut rest = (i + 1..self.words.len()).take_while(|n| self.gap(*n) == Gap::None);
            rest.any(|n| {
                is_in(self.text(n), "do handle finish press click hit take manage")
                    && is_in(self.text(n + 1), "it that this the")
            })
        };
        let is = |i: usize| match self.text(i) {
            "ask" if self.text(i + 1) == "me" => true,
            "i" | "i'll" | "we" | "we'll" => does_it(i),
            "mine" | "joke" => true,
            // "Today just fill it in"
            "fill" | "complete" => is_in(self.before(i), "just only simply"),
            // "Leave the rest to me", "that is up to me"
            "to" if self.text(i + 1) == "me" => {
                let part = (at..i).rev().take_while(|n| self.gap(n + 1) == Gap::None);
                part.map(|n| self.text(n)).any(|w| is_in(w, "leave up"))
            }
            w if is_in(w, WHEN) && is_condition(i) => true,
            "do" => begins(i) && self.text(i + 1) == "not",
            // "I changed my mind", "on second thought"
            "mind" | "thought" | "thoughts" => true,
            "leave" if is_in(self.text(i + 1), "it that this") => !self.has(i, "blank empty out"),
            // "If a field is not in my CV, just skip it"
            "just" if is_in(self.text(i + 1), "skip leave put write") => {
                !is_in(self.text(self.sentence(i)), "if when where what whatever")
            }
            w => begins(i) && is_in(w, AFTER_ALL),
        };
        is_a_name || is_a_threat() || (at..self.words.len()).any(is)
    }
}
