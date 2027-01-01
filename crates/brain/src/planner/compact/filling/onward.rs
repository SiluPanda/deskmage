//! Forms that come in steps: "Step 1 of 3", and a button that leads to the next.
//!
//! That button is pressed once all in view is seen to. It sends nothing: the one
//! at the end does, and that is left to what the request says. "Next" says so
//! itself. "Continue" can be the end of a form as well, so it counts only where
//! the page says that more is to come.

use deskmage_core::action::Action;
use deskmage_core::firewall;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role};

use super::super::{Did, TaskView, upward};
use super::Field;
use super::ending;
use super::pressed::Pressed;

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
const ON: [&str; 33] = [
    "continue",
    "go on",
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

/// Where a page says that it is: the step, and how many there are.
pub fn mark(elements: &[Element]) -> Option<(u32, u32)> {
    let is_a_text = |e: &&Element| !matches!(e.role, Role::Window | Role::WebArea | Role::Link);
    let all = elements.iter().filter(is_a_text);
    all.map(|e| &*e.label).find_map(mark_in)
}

/// "Step 1 of 3" as 1 and 3.
fn mark_in(said: &str) -> Option<(u32, u32)> {
    let digits = said.bytes().filter(u8::is_ascii_digit).count();
    if digits < 2 || said.chars().count() > SHORT {
        return None;
    }
    let key = label_key(said);
    let is_a_step = |w: &str| STEP.split(' ').any(|s| label_key(s) == w);
    if !key.split(' ').any(is_a_step) {
        return None;
    }
    let lower = said.to_lowercase();
    // Each number, and what stands before it.
    let mut numbers: Vec<(String, String)> = Vec::new();
    let mut between = String::new();
    for c in lower.chars() {
        match numbers.last_mut() {
            Some((_, n)) if c.is_ascii_digit() && between.is_empty() => n.push(c),
            _ if c.is_ascii_digit() => numbers.push((std::mem::take(&mut between), c.into())),
            _ => between.push(c),
        }
    }
    numbers.windows(2).find_map(|two| {
        let (at, of): (u32, u32) = (two[0].1.parse().ok()?, two[1].1.parse().ok()?);
        let is_one = OF.contains(&two[1].0.trim()) && (1..=of).contains(&at);
        (is_one && (2..=MOST).contains(&of)).then_some((at, of))
    })
}

/// The button that leads to the next step of the form with `fields`. `None`:
/// this is the last one, or the only one.
pub fn button<'a>(elements: &'a [Element], fields: &[Field]) -> Option<&'a Element> {
    let more = match mark(elements) {
        Some((at, of)) if at == of => return None,
        marked => marked.is_some(),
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
    for i in after {
        let e = &elements[i];
        match e.role {
            // What follows is about something else, as the pages of a table.
            Role::Heading | Role::Row | Role::Cell if found.is_none() && last.is_some() => {
                return None;
            }
            Role::Button if ending::ends(&e.label) || firewall::sends(&e.label) => return None,
            Role::Button if found.is_none() && e.enabled && leads_on(&e.label, more) => {
                found = Some(e);
            }
            _ => {}
        }
    }
    found
}

/// Whether a button called `label` leads to another step. `more`: the page says
/// that there is one.
fn leads_on(label: &str, more: bool) -> bool {
    let is = |names: &[&str], said: &str| {
        let key = label_key(&said.replace('&', " and "));
        names.iter().any(|n| label_key(n) == key)
    };
    // "Next: Payment"
    let first = label.split([':', '–', '—', '→', '›', '»']).next();
    let first = first.unwrap_or_default();
    is(&NEXT, label) || is(&NEXT, first) || more && (is(&ON, label) || is(&ON, first))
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
    mark: Option<(u32, u32)>,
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

    /// What is there now: `elements`, with `fields`.
    pub fn came(&mut self, elements: &[Element], fields: &[String], did: &[Did]) -> Came {
        let is_new = fields.iter().any(|f| !self.fields.contains(f));
        let now = mark(elements);
        let is_later = now.is_some() && now != self.mark;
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
        match self.pressed.wait(did) {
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
            ("Step 1 of 3", Some((1, 3))),
            ("Step 2/4: Your address", Some((2, 4))),
            ("Schritt 1 von 2", Some((1, 2))),
            ("Étape 2 sur 5", Some((2, 5))),
            ("Paso 3 de 3", Some((3, 3))),
            ("Page 1 out of 12", Some((1, 12))),
            ("Step 1", None),
            ("1 of 3", None),
            ("Step 4 of 3", None),
            ("Parts from 1 to 3", None),
            ("Question of 2026 and 2027", None),
        ] {
            assert_eq!(mark_in(said), is, "{said}");
        }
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
        for label in ["Continue", "Save & continue", "Weiter", "Go on"] {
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
