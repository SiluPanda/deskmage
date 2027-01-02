//! Forms that come in steps: "Step 1 of 3", and a button that leads to the next.
//!
//! That button is pressed once all in view is seen to. It sends nothing: the one
//! at the end does, and that is left to what the request says. "Next" says so
//! itself. "Continue" can be the end of a form as well, so it counts only where
//! the page says that more is to come, or where the request says to send the
//! form: then it is right either way, if there is nothing else to press.

use deskmage_core::action::Action;
use deskmage_core::firewall;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role};

use super::super::{Did, TaskView, upward};
use super::Field;
use super::beside::{is_part_of, theirs};
use super::ending;
use super::pressed::{Pressed, refuses};

/// What leads to the next step, and to nothing else.
const NEXT: [&str; 38] = [
    "next",
    "next step",
    "next page",
    "next section",
    "next question",
    "go to next step",
    "go to the next step",
    "nächster schritt",
    "nächste seite",
    "zum nächsten schritt",
    "siguiente",
    "siguiente paso",
    "paso siguiente",
    "página siguiente",
    "suivant",
    "étape suivante",
    "page suivante",
    "avanti",
    "passo successivo",
    "pagina successiva",
    "volgende",
    "volgende stap",
    "volgende pagina",
    "następny",
    "następny krok",
    "następna strona",
    "próximo",
    "próximo passo",
    "próxima etapa",
    "próxima página",
    "seguinte",
    "nästa",
    "nästa steg",
    "næste",
    "neste",
    "seuraava",
    "下一步",
    "次へ",
];
/// What leads there as well, where there is another step.
const ON: [&str; 36] = [
    "continue",
    "go on",
    "move on",
    "carry on",
    "keep going",
    "proceed",
    "save and continue",
    "save and next",
    "continue to next step",
    "continue to the next step",
    "weiter",
    "fortfahren",
    "speichern und weiter",
    "continuar",
    "guardar y continuar",
    "salvar e continuar",
    "guardar e continuar",
    "avançar",
    "continuer",
    "poursuivre",
    "enregistrer et continuer",
    "continua",
    "prosegui",
    "salva e continua",
    "verder",
    "ga verder",
    "doorgaan",
    "opslaan en verder",
    "dalej",
    "kontynuuj",
    "zapisz i kontynuuj",
    "fortsätt",
    "fortsett",
    "fortsæt",
    "jatka",
    "devam",
];
/// The same with where it leads: "Continue to payment".
const ON_TO: [&str; 14] = [
    "continue to",
    "go on to",
    "move on to",
    "proceed to",
    "go to step",
    "weiter zu",
    "weiter zum",
    "weiter zur",
    "continuar a",
    "continuer vers",
    "continua con",
    "prosegui con",
    "verder naar",
    "przejdź do",
];
/// What a part of a form is called, where the page says which one this is.
const STEP: &str = "step steps page section part question stage schritt seite abschnitt teil frage \
                    étape etape partie question paso página pagina parte sección pregunta etapa \
                    passo fase passaggio sezione domanda stap deel vraag krok strona część etap \
                    pytanie steg sida side trin vaihe";
/// What stands between the two numbers.
const OF: [&str; 12] = [
    "/", "of", "out of", "von", "de", "sur", "di", "van", "z", "av", "af", "|",
];
/// A page says it in few words.
const SHORT: usize = 80;
/// No form has more steps.
const MOST: u32 = 30;

/// Where a page says that it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// The step, and how many there are.
    at: u32,
    of: u32,
    /// It calls it a step, or a page. Else there are only the two numbers, and
    /// those can be about the pictures of a show.
    is_named: bool,
}

impl Mark {
    /// Whether `self` is where the page is after `before`.
    fn is_after(self, before: Option<Mark>) -> bool {
        let is_next = |b: Mark| self.of == b.of && self.at == b.at + 1;
        match self.is_named {
            true => before != Some(self),
            false => before.is_some_and(is_next),
        }
    }
}

fn mark(elements: &[Element]) -> Option<Mark> {
    let is_a_text = |e: &&Element| !matches!(e.role, Role::Window | Role::WebArea | Role::Link);
    let all = elements.iter().filter(is_a_text);
    let mut marks: Vec<Mark> = all.filter_map(|e| mark_in(&e.label)).collect();
    // The first of its kind.
    marks.sort_by_key(|m| !m.is_named);
    marks.first().copied()
}

/// "Step 1 of 3" as 1 and 3. And "Your details (1/3)", or "1 of 3" and no more.
fn mark_in(said: &str) -> Option<Mark> {
    let digits = said.bytes().filter(u8::is_ascii_digit).count();
    if digits < 2 || said.chars().count() > SHORT {
        return None;
    }
    let key = label_key(said);
    let is_a_step = |w: &str| STEP.split(' ').any(|s| label_key(s) == w);
    let is_named = key.split(' ').any(is_a_step);
    let lower = said.trim().to_lowercase();
    let in_brackets = lower.strip_suffix(')').and_then(|s| s.rsplit_once('('));
    let said = in_brackets
        .filter(|_| !is_named)
        .map_or(&*lower, |(_, s)| s);
    // Each number, and what stands before it.
    let mut numbers: Vec<(String, String)> = Vec::new();
    let mut between = String::new();
    for c in said.chars() {
        match numbers.last_mut() {
            Some((_, n)) if c.is_ascii_digit() && between.is_empty() => n.push(c),
            _ if c.is_ascii_digit() => numbers.push((std::mem::take(&mut between), c.into())),
            _ => between.push(c),
        }
    }
    let is_all = numbers.len() == 2 && numbers[0].0.is_empty() && between.is_empty();
    if !is_named && !is_all {
        return None;
    }
    numbers.windows(2).find_map(|two| {
        let (at, of): (u32, u32) = (two[0].1.parse().ok()?, two[1].1.parse().ok()?);
        let is_one = OF.contains(&two[1].0.trim()) && (1..=of).contains(&at);
        (is_one && (2..=MOST).contains(&of)).then_some(Mark { at, of, is_named })
    })
}

/// The button that leads to the next step of the form with `fields`. `None`:
/// this is the last one, or the only one. `is_sent`: the request says to send
/// the form.
pub fn button<'a>(elements: &'a [Element], fields: &[Field], is_sent: bool) -> Option<&'a Element> {
    let more = match mark(elements) {
        Some(m) if m.at == m.of && m.is_named && !is_sent => return None,
        marked => is_sent || marked.is_some_and(|m| m.at < m.of),
    };
    let last = fields.iter().flat_map(|f| f.at.iter().copied()).max();
    let page = |i: usize| upward(elements, i).find(|a| elements[*a].role == Role::WebArea);
    let first = || elements.iter().position(|e| e.role == Role::WebArea);
    let from = last.or_else(first)?;
    let of = if last.is_some() {
        page(from)
    } else {
        Some(from)
    };
    let after = (from + 1..elements.len()).filter(|i| page(*i) == of);
    let mut found = None;
    let of_the_form = theirs(elements, fields);
    for i in after {
        let e = &elements[i];
        match e.role {
            // What follows is about something else, as the pages of a table.
            Role::Heading | Role::Row | Role::Cell if found.is_none() && last.is_some() => {
                return None;
            }
            Role::Button if !of_the_form[i] => {}
            Role::Button if fields.iter().any(|f| is_part_of(elements, i, f)) => {}
            Role::Button if ending::ends(&e.label) || firewall::sends(&e.label) => return None,
            Role::Button if found.is_none() && e.enabled && leads_on(&e.label, more) => {
                found = Some(e);
            }
            _ => {}
        }
    }
    found
}

/// Whether a button called `label` leads to another step. `more`: there is one,
/// or this is the button to press either way.
pub fn leads_on(label: &str, more: bool) -> bool {
    let plain = |said: &str| label_key(&said.replace('&', " and "));
    let is = |names: &[&str], said: &str| {
        let key = plain(said);
        names.iter().any(|n| label_key(n) == key)
    };
    // "Next: Payment"
    let first = label.split([':', '–', '—', '→', '›', '»']).next();
    let first = first.unwrap_or_default();
    let is_on_to = || {
        let key = plain(label);
        ON_TO
            .iter()
            .any(|to| key.starts_with(&format!("{} ", label_key(to))))
    };
    let leads_on = || is(&ON, label) || is(&ON, first) || is_on_to();
    is(&NEXT, label) || is(&NEXT, first) || more && leads_on()
}

/// Whether the request is about the step in view only.
pub fn stays(request: &str) -> bool {
    // (The form "on this page" is all of it.)
    const HERE: [&str; 10] = [
        "only this page",
        "just this page",
        "this page only",
        "this step",
        "first page",
        "first step",
        "page 1",
        "step 1",
        "page one",
        "step one",
    ];
    let key = format!(" {} ", label_key(request));
    HERE.iter().any(|h| key.contains(&format!(" {h} ")))
}

/// A press on that button.
#[derive(Clone)]
pub struct Onward {
    pressed: Pressed,
    /// Where the page said that it was, and the fields that were in view.
    mark: Option<Mark>,
    fields: Vec<String>,
}

/// What came of it.
#[derive(Debug, PartialEq)]
pub enum Came {
    /// Another step is in view. `anew`: in place of the one before.
    Step { anew: bool },
    /// It may still come.
    Wait(Box<Action>),
    /// The page stays as it is.
    Nothing,
}

impl Onward {
    /// `view` is what there is just before the press on `button`, with the
    /// `fields` in it: their keys.
    pub fn new(button: &Element, view: &TaskView, fields: Vec<String>) -> Option<Onward> {
        Some(Onward {
            mark: mark(&view.screen.as_deref()?.elements),
            pressed: Pressed::new(button, view)?,
            fields,
        })
    }

    pub fn button(&self) -> &str {
        &self.pressed.button
    }

    /// What the page says since.
    pub fn news(&self, elements: &[Element]) -> Vec<String> {
        self.pressed.news(elements)
    }

    /// Whether it was the end of the form after all: the page says that it took
    /// it, in `view`.
    pub fn has_ended_it(&self, view: &TaskView) -> bool {
        self.pressed.is_said(view)
    }

    /// What is there now: `elements`, with `fields`.
    pub fn came(&mut self, elements: &[Element], fields: &[String], did: &[Did]) -> Came {
        let is_new = fields.iter().any(|f| !self.fields.contains(f));
        let is_later = mark(elements).is_some_and(|now| now.is_after(self.mark));
        // Nothing to fill in: all that was told, to look at once more.
        let has = |is: &dyn Fn(&str) -> bool| {
            let mut buttons = elements.iter().enumerate().filter(|(i, e)| {
                e.role == Role::Button
                    && upward(elements, *i).any(|a| elements[a].role == Role::WebArea)
            });
            buttons.any(|(_, e)| is(&e.label))
        };
        let is_a_summary = fields.is_empty()
            && !self.fields.is_empty()
            && !has(&|l| l == self.pressed.button)
            && has(&|_| true);
        if is_new || is_later || is_a_summary {
            let left = self.fields.iter().filter(|f| fields.contains(f)).count();
            return Came::Step {
                anew: is_later || left * 2 <= self.fields.len(),
            };
        }
        // "Please enter your name."
        let is_refused = self.news(elements).iter().any(|t| refuses(t));
        match self.pressed.wait(did).filter(|_| !is_refused) {
            Some(wait) => Came::Wait(Box::new(wait)),
            None => Came::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_says_which_step_it_is() {
        for (said, is) in [
            ("Step 1 of 3", Some((1, 3, true))),
            ("Step 2/4: Your address", Some((2, 4, true))),
            ("Your address (step 2 of 4)", Some((2, 4, true))),
            ("Schritt 1 von 2", Some((1, 2, true))),
            ("Étape 2 sur 5", Some((2, 5, true))),
            ("Paso 3 de 3", Some((3, 3, true))),
            ("Page 1 out of 12", Some((1, 12, true))),
            ("1 of 3", Some((1, 3, false))),
            (" 2 / 3 ", Some((2, 3, false))),
            ("Book a tour (1/3)", Some((1, 3, false))),
            ("(3 von 3)", Some((3, 3, false))),
            ("Step 1", None),
            ("Step 4 of 3", None),
            ("4/3", None),
            ("1/3 cup of sugar", None),
            ("Room 1/3", None),
            ("From 1/3 to 2/3", None),
            ("24/7", None),
            ("1/31", None),
            ("Parts from 1 to 3", None),
            ("Question of 2026 and 2027", None),
        ] {
            let mark = mark_in(said).map(|m| (m.at, m.of, m.is_named));
            assert_eq!(mark, is, "{said}");
        }
    }

    #[test]
    fn numbers_alone_count_as_the_next_step_only_if_they_go_on_by_one() {
        let mark = |said: &str| mark_in(said).unwrap();
        for (before, now, is) in [
            ("Step 1 of 3", "Step 2 of 3", true),
            ("Step 1 of 3", "Step 2 of 4", true),
            ("Step 2 of 3", "Step 2 of 3", false),
            ("(1/3)", "(2/3)", true),
            ("(1/3)", "(1/3)", false),
            ("(1/3)", "(3/3)", false),
            ("(1/3)", "(2/5)", false),
        ] {
            assert_eq!(
                mark(now).is_after(Some(mark(before))),
                is,
                "{before}, {now}"
            );
        }
        assert!(mark("Step 1 of 3").is_after(None));
        assert!(!mark("1/3").is_after(None));
    }

    #[test]
    fn a_request_can_be_about_one_step() {
        for (request, is) in [
            ("fill in the form on this page for Anna Berg", false),
            ("fill in the form for Anna Berg, only this page", true),
            ("fill in step 1 of the form", true),
            ("fill in the form step by step", false),
        ] {
            assert_eq!(stays(request), is, "{request}");
        }
    }

    #[test]
    fn some_buttons_lead_on_and_some_only_where_there_is_more() {
        for label in [
            "Next",
            "Next step",
            "NEXT ›",
            "Next: Payment",
            "Nächster Schritt",
        ] {
            assert!(leads_on(label, false), "{label}");
        }
        for label in [
            "Continue",
            "Save & continue",
            "Weiter",
            "Go on",
            "Continue to payment",
            "Weiter zur Zahlung",
        ] {
            assert!(leads_on(label, true), "{label}");
            assert!(!leads_on(label, false), "{label}");
        }
        for label in [
            "Next day delivery",
            "Back",
            "Send",
            "Continue shopping",
            "Submit",
            "",
        ] {
            assert!(!leads_on(label, true), "{label}");
        }
    }
}
