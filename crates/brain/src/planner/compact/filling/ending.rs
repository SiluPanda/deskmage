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

use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role};

use super::{Field, after};
use crate::task::order_to_save;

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
                         tomorrow tonight later";
/// When else it can be meant for.
const LATER: &str = "tomorrow tonight morning noon afternoon evening night midnight week weekend \
                     month monday tuesday wednesday thursday friday saturday sunday";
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
        let is_sent = ![&first, &asks]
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
    let ends = |e: &Element| {
        let mut words = SAVE.iter().chain(SUBMIT);
        words.any(|w| starts_with(&plain(&e.label), w))
    };
    below(elements, fields).any(ends)
}

/// Whether the button called `label` sends the form.
pub fn sends(label: &str) -> bool {
    after(label, SUBMIT).is_some()
}

/// Whether it saves the form, and does no more.
pub fn saves(label: &str) -> bool {
    starts_with(&plain(label), SAVE[0]) && !sends(label)
}

/// The buttons after `fields`, or else on the page.
fn below<'a>(elements: &'a [Element], fields: &[Field]) -> impl Iterator<Item = &'a Element> {
    let last = fields.iter().flat_map(|f| f.at.iter().copied()).max();
    let page = || elements.iter().position(|e| e.role == Role::WebArea);
    let after = elements.iter().skip(last.or_else(page).unwrap_or(0));
    after.filter(|e| e.role == Role::Button)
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
    const WAITS: &str = "worry wait ask bother asking waiting further delay close reload";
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
    if is_in(text(0), "i we he she they you") {
        let verb = 1 + usize::from(is_in(text(1), "just already"));
        let has = text(verb) == "have" && !is_in(text(verb + 1), "to it");
        if has || is_in(text(verb), GOT) {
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
    let is = is_in(text(not), WAITS) || stays || need > 0 && is_in(text(not), LOOKS);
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
    let is_sending = |at: &usize| is_in(&said[*at].text, SENDS);
    (0..said.len()).filter(is_sending).any(|at| {
        let mut before = Vec::new();
        for i in (1..=at).rev().take(5) {
            if said[i].gap > Gap::None {
                break;
            }
            before.push(&*said[i - 1].text);
        }
        // "Do not forget to submit it"
        let is = |words| before.iter().any(|w| is_in(w, words));
        is(NOT) && !is("forget")
    })
}

/// Whether somebody but the one who reads `said` is to look at the form.
fn is_looked_at(said: &[Word]) -> bool {
    let looks = |at: &usize| is_in(&said[*at].text, LOOKS);
    (0..said.len()).filter(looks).any(|at| {
        let from = (0..=at).rev().find(|i| said[*i].gap == Gap::Sentence);
        let mut before = (from.unwrap_or(0)..at).rev();
        let who = before.find(|i| said[*i].text == "you" || is_somebody(said, *i));
        who.is_some_and(|i| said[i].text != "you")
    })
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
            let order = order.filter(|_| self.colon.is_none_or(|colon| at < colon));
            // "Submit it. I mean, I will submit it."
            is_sent &= order.is_some() || !button.is_to_send() || self.is_past(at);
            if order.is_some() {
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
        // Theirs comes last, and not just as "please submit it by Friday".
        // "Press officer" is a job.
        let has_a_name = !button.called.is_empty() && button.starts != OTHER;
        let is_theirs = self.colon.is_some()
            || at > 0 && self.gap(at) == Gap::Sentence && button.starts != OTHER
            || is_in(self.before(at), "and then")
            || has_a_name;
        if !is_theirs || self.is_held_back(at) {
            return None;
        }
        let to = self.understood(end)?;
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
        let is_no = |at: usize| match self.text(at) {
            "not" => self.gap(at) > Gap::None,
            w => is_in(w, "never no nope nothing"),
        };
        let sentence = self.sentence(order);
        let one_before = self.sentence(sentence.saturating_sub(1));
        // What goes in the form is not about it.
        let (all, near) = match self.colon {
            Some(_) => (0, one_before),
            None => (one_before, sentence),
        };
        (all..self.words.len()).any(asks_first)
            || (all..order).any(|i| waits(i) || self.rules_out(i))
            || (near..order).any(is_others)
            || (sentence..order).any(|i| is_later(i) || is_no(i))
            || is_looked_at(&self.words[all..])
            || self.before(order) == "only"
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
        let is = |i: usize| match self.text(i) {
            "ask" if self.text(i + 1) == "me" => true,
            w if is_in(w, WHEN) && is_condition(i) => true,
            "do" => begins(i) && self.text(i + 1) == "not",
            // "I changed my mind", "on second thought"
            "mind" | "thought" | "thoughts" => true,
            "leave" if self.text(i + 1) == "it" => !self.has(i, "blank empty out"),
            w => begins(i) && is_in(w, AFTER_ALL),
        };
        (at..self.words.len()).any(is)
    }
}
