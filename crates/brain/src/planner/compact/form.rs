//! A form that is to be filled in: what it asks, what it says about that, and
//! what each of its fields takes.
//!
//! Browsers give the same page in different ways. The label of a field is a
//! text before it in most, a group in Firefox on Windows, and around the field
//! where the page has it so. A date is a field, a group, or has a role of its
//! own, and that has three names. What they share is the order, which is the
//! one of reading, and that a field is called what its label says.

use std::ops::Range;

use deskmage_core::action::Action;
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::geometry::Rect;
use deskmage_core::runner::are_a_date;
use deskmage_core::snapshot::{Element, Role};
use deskmage_core::texts::Texts;

use super::{named, one_line};
use crate::task::days::{self, Day, Notation, Order};

/// The most of a name, a hint or a choice that anybody needs.
const MAX_NAME: usize = 160;
const MAX_HINT: usize = 300;

/// What a field takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Takes {
    Text,
    Number,
    /// Which year, and not how many.
    Year,
    /// As in 2027-01-31, 2027-01, 14:30, and the first and the last together.
    Day,
    Month,
    Time,
    DayAndTime,
    /// An entry of a list. Which it has shows once it is open.
    Entry,
    /// Yes or no.
    Tick,
    One(Vec<String>),
    Any(Vec<String>),
    /// A password. Nobody but the user writes that.
    Secret,
}

/// A question of a form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The elements that answer it: one, or a box for each choice.
    pub at: Vec<usize>,
    /// What is around all of those boxes.
    pub group: Option<usize>,
    pub name: String,
    /// What the form says about it besides.
    pub hint: String,
    /// Whether the form says that it needs this.
    pub must: bool,
    /// Or that it does not.
    pub optional: bool,
    pub takes: Takes,
    /// What it holds. A list always shows an entry, chosen or not.
    pub holds: Option<String>,
    /// How it wants a date to be written, if it is a field for text.
    pub shape: Option<Notation>,
    /// Which number of a date comes first in one that is made for dates.
    pub order: Option<Order>,
}

impl Field {
    /// What its boxes are called, if it has some.
    pub fn boxes(&self) -> &[String] {
        match &self.takes {
            Takes::One(of) | Takes::Any(of) => of,
            _ => &[],
        }
    }

    fn new(at: usize, label: &str, takes: Takes) -> Field {
        let (name, must) = tidy(label);
        Field {
            at: vec![at],
            group: None,
            name,
            hint: String::new(),
            must,
            optional: is_optional(label),
            takes,
            holds: None,
            shape: Notation::asked(label),
            order: None,
        }
    }

    /// Adds to what is said about it.
    fn say(&mut self, more: &str) {
        self.optional |= is_optional(more);
        self.shape = self.shape.or_else(|| Notation::asked(more));
        // "Required", and nothing else.
        let only_marks = || {
            let said = label_key(more);
            let of_no_use = ["this", "field", "is", "a"];
            let mut words = said.split(' ').filter(|w| !of_no_use.contains(w));
            words.next().is_some_and(says_needed) && words.next().is_none()
        };
        if self.takes != Takes::Tick && only_marks() {
            self.must = true;
            return;
        }
        let known = label_key(&self.hint).contains(&label_key(more));
        if known || same(more, &self.name) {
            return;
        }
        let all = format!("{} {more}", self.hint);
        self.hint = one_line(&all, MAX_HINT);
    }

    /// Does it ask for a promise? Nobody but the user gives one.
    pub fn is_a_promise(&self) -> bool {
        const PROMISES: [&str; 12] = [
            "agree",
            "accept",
            "consent",
            "confirm",
            "certify",
            "acknowledge",
            "authorize",
            "authorise",
            "declare",
            "terms",
            "privacy",
            "have read",
        ];
        let words = format!(" {} ", label_key(&self.name));
        self.takes == Takes::Tick && PROMISES.iter().any(|p| words.contains(&format!(" {p} ")))
    }

    /// Whether nothing is in it. A list then often shows what to do with it.
    pub fn is_empty(&self) -> bool {
        // As keys: without accents.
        const CHOOSE: [&str; 30] = [
            "choose",
            "select",
            "pick",
            "please",
            "bitte",
            "auswahlen",
            "wahlen",
            "wahle",
            "choisir",
            "choisissez",
            "selectionner",
            "selectionnez",
            "veuillez",
            "elige",
            "elija",
            "escoge",
            "selecciona",
            "seleccione",
            "seleccionar",
            "escolha",
            "selecione",
            "selecionar",
            "scegli",
            "scegliere",
            "seleziona",
            "selezionare",
            "kies",
            "selecteer",
            "wybierz",
            "vælg",
        ];
        let held = self.holds.as_deref().map(label_key);
        match self.takes {
            Takes::Entry => held
                .is_none_or(|h| h.is_empty() || h.split(' ').take(2).any(|w| CHOOSE.contains(&w))),
            _ => held.is_none(),
        }
    }

    /// Whether a time belongs in it, too.
    fn asks_for_a_time(&self) -> bool {
        let said = format!("{} {}", label_key(&self.name), label_key(&self.hint));
        let mut words = said.split(' ');
        words.any(|w| {
            matches!(
                w,
                "hh" | "time" | "uhrzeit" | "heure" | "hora" | "ora" | "tijd"
            )
        })
    }

    /// Is the day it asks for one that has been?
    fn is_past(&self) -> bool {
        const BEEN: [&str; 49] = [
            "purchase",
            "purchased",
            "bought",
            "acquired",
            "lost",
            "missing",
            "incident",
            "accident",
            "damage",
            "happened",
            "happen",
            "occurred",
            "occur",
            "joined",
            "shipped",
            "graduated",
            "graduation",
            "was",
            "did",
            "kaufdatum",
            "kauf",
            "gekauft",
            "verloren",
            "verlust",
            "vorfall",
            "vorfalls",
            "unfall",
            "schaden",
            "achat",
            "perte",
            "perdu",
            "sinistre",
            "compra",
            "perdida",
            "perdio",
            "incidente",
            "accidente",
            "siniestro",
            "acquisto",
            "smarrimento",
            "sinistro",
            "perda",
            "acidente",
            "aankoop",
            "aankoopdatum",
            "gekocht",
            "zakupu",
            "zguby",
            "wypadku",
        ];
        let said = format!("{} {}", label_key(&self.name), label_key(&self.hint));
        said.split(' ').any(|w| BEEN.contains(&w))
    }

    /// Is it the day that somebody was born? Nobody says that without the year.
    fn is_of_birth(&self) -> bool {
        const BORN: [&str; 11] = [
            "birth",
            "born",
            "geburt",
            "naissance",
            "nacimiento",
            "nascimento",
            "nascita",
            "geboorte",
            "urodzenia",
            "fødsel",
            "fodelse",
        ];
        let name = label_key(&self.name);
        BORN.iter().any(|w| name.contains(w)) || name.split(' ').any(|w| w == "dob")
    }
}

/// What a form says of a field that it needs.
fn says_needed(word: &str) -> bool {
    const WORDS: [&str; 20] = [
        "required",
        "mandatory",
        "pflichtfeld",
        "pflichtangabe",
        "erforderlich",
        "pflicht",
        "obligatoire",
        "requis",
        "obligatorio",
        "obligatoria",
        "requerido",
        "obbligatorio",
        "obbligatoria",
        "richiesto",
        "obrigatorio",
        "obrigatoria",
        "verplicht",
        "wymagane",
        "obligatorisk",
        "pakrævet",
    ];
    WORDS.contains(&word)
}

/// A label without what only marks it, and whether it says that the field is
/// needed.
fn tidy(label: &str) -> (String, bool) {
    let mut name = one_line(label, MAX_NAME);
    let mut must = false;
    loop {
        let bare = name
            .trim_end_matches([' ', ':', '*'])
            .trim_start_matches(['*', ' ']);
        must |= name.starts_with('*') || name[bare.len()..].contains('*');
        let bare = match mark(bare) {
            Some((before, needed)) => {
                must |= needed;
                before
            }
            None => bare,
        };
        if bare == name {
            return (name, must);
        }
        name = bare.to_string();
    }
}

/// What is before the mark at the end of `label`, as in "Phone (required)" and
/// "Telefon - Pflichtfeld", and whether that says that the field is needed.
fn mark(label: &str) -> Option<(&str, bool)> {
    let inside = label.strip_suffix([')', ']']);
    let (before, word) = match inside {
        Some(label) => label.rsplit_once(['(', '['])?,
        None => label.rsplit_once([" - ", " – ", ", "].iter().find(|b| label.contains(**b))?)?,
    };
    let word = label_key(word);
    let needed = says_needed(&word);
    (needed || is_optional(&word) && !word.contains(' ')).then_some((before, needed))
}

/// Whether a form says here that something can stay empty.
fn is_optional(said: &str) -> bool {
    const WORDS: [&str; 14] = [
        "optional",
        "freiwillig",
        "optionnel",
        "optionnelle",
        "facultatif",
        "facultative",
        "opcional",
        "facultativo",
        "facoltativo",
        "facoltativa",
        "optioneel",
        "facultatief",
        "opcjonalnie",
        "opcjonalne",
    ];
    label_key(said).split(' ').any(|w| WORDS.contains(&w))
}

/// Whether a label says anything. Chrome on Linux calls a box by what is in it,
/// with a mark for each thing that is no text.
fn says_a_name(label: &str) -> bool {
    label.chars().any(char::is_alphanumeric)
}

fn same(a: &str, b: &str) -> bool {
    label_key(&tidy(a).0) == label_key(&tidy(b).0)
}

/// Is that a name for a number that has to be worked out or looked up? A
/// phone number is not: nobody adds to it. "How many" can also be said below
/// the name.
fn asks_for_a_number(name: &str, hint: &str) -> bool {
    const ASKS: [&str; 23] = [
        "nights",
        "persons",
        "adults",
        "price",
        "cost",
        "costs",
        "income",
        "weight",
        "headcount",
        "how many",
        "how much",
        "number of",
        "hours",
        "years",
        "months",
        "days",
        "weeks",
        "age",
        "total",
        "amount",
        "quantity",
        "salary",
        "year",
    ];
    let words = format!(" {} ", label_key(name));
    let below = label_key(hint);
    let units = [
        "kg", "km", "kwh", "cm", "euros", "dollars", "pounds", "percent", "miles",
    ];
    ASKS.iter().any(|a| words.contains(&format!(" {a} ")))
        || units.iter().any(|u| words.contains(&format!(" in {u} ")))
        || below.starts_with("how many")
        || below.starts_with("how much")
}

/// Is that a name for a year, as in "Year of birth"? One for "Income per year"
/// or "Kilometres a year" is not.
fn asks_for_a_year(name: &str) -> bool {
    let key = label_key(name);
    let words: Vec<&str> = key.split(' ').collect();
    let of_each = ["per", "a", "each", "every", "this", "last", "next"];
    let year = |i: usize| words[i] == "year" && (i == 0 || !of_each.contains(&words[i - 1]));
    let counts = ["how", "number", "total", "years", "amount"];
    (0..words.len()).any(year) && !words.iter().any(|w| counts.contains(w))
}

/// What stands in a form, in the order of reading.
enum Item {
    /// A text, and where: the name of the field after it, or about one.
    Said(usize, String),
    Field(Field),
    /// A heading or a button. Nothing after it is about the field before it.
    /// Where the button is: it can have a caption as well.
    End(Option<usize>),
}

struct Reader<'a> {
    elements: &'a [Element],
    texts: Texts<'a>,
}

fn is_a_date(r: &Role) -> bool {
    matches!(r, Role::Other(r) if r.contains("date") || r.contains("time"))
}

pub fn is_a_box(r: &Role) -> bool {
    matches!(r, Role::CheckBox | Role::RadioButton)
}

pub fn is_a_field(r: &Role) -> bool {
    let list = *r == Role::PopUpButton;
    r.is_text_input() || is_a_box(r) || list || r.is_number_box() || is_a_date(r)
}

impl Reader<'_> {
    fn new(elements: &[Element]) -> Reader<'_> {
        let texts = Texts::new(elements);
        Reader { elements, texts }
    }

    fn inside(&self, i: usize) -> Range<usize> {
        self.texts.inside(i)
    }

    /// What `i` says, if it can be the name of a field, or about one.
    fn own_text(&self, i: usize) -> Option<String> {
        let own = self.texts.own(i)?;
        Some(one_line(&own, MAX_HINT))
    }

    /// What a date or a time at `i` takes, if one is there.
    fn date(&self, i: usize) -> Option<Takes> {
        let e = &self.elements[i];
        let parts = self.inside(i).filter(|p| {
            let r = &self.elements[*p].role;
            matches!(r, Role::TextField) || r.is_number_box()
        });
        let parts: Vec<&str> = parts.map(|p| self.elements[p].label.as_str()).collect();
        let by_parts = are_a_date(parts.iter().copied());
        let whole = match e.role {
            Role::TextField => by_parts,
            // Its parts are right in it, or it has a name.
            Role::Group => by_parts && says_a_name(&e.label),
            _ => is_a_date(&e.role),
        };
        if !whole {
            return None;
        }
        let has = |word: &str| parts.iter().any(|p| label_key(p).starts_with(word));
        Some(match (has("day"), has("month"), has("hour")) {
            (true, _, true) => Takes::DayAndTime,
            (true, _, false) => Takes::Day,
            (false, true, _) => Takes::Month,
            (false, false, true) => Takes::Time,
            _ => match &e.role {
                Role::Other(r) if !r.contains("date") => Takes::Time,
                _ => Takes::Day,
            },
        })
    }

    /// Which part of the date at `i` comes first.
    fn order(&self, i: usize) -> Option<Order> {
        let at = |word: &str| {
            let mut parts = self.inside(i);
            parts.position(|p| label_key(&self.elements[p].label).split(' ').next() == Some(word))
        };
        let (day, month, year) = (at("day")?, at("month")?, at("year"));
        Some(match () {
            () if year.is_some_and(|y| y < month) => Order::YearMonthDay,
            () if month < day => Order::MonthDayYear,
            () => Order::DayMonthYear,
        })
    }

    /// Whether some part of the date at `i` is set. An empty one is 0, or
    /// shows a letter for each digit.
    fn date_is_set(&self, i: usize) -> bool {
        self.inside(i)
            .filter_map(|p| self.elements[p].value.as_deref())
            .any(|v| v.trim().parse::<u32>().is_ok_and(|n| n > 0))
    }

    /// The question that `i` holds together with all its boxes.
    fn question(&self, i: usize) -> Option<Field> {
        let e = &self.elements[i];
        let fields: Vec<usize> = self
            .inside(i)
            .filter(|f| is_a_field(&self.elements[*f].role))
            .collect();
        let first = &self.elements[*fields.first()?].role;
        let alike = fields.iter().all(|f| self.elements[*f].role == *first);
        let named = says_a_name(&e.label);
        if !named || !alike || !is_a_box(first) {
            return None;
        }
        let choices: Vec<&str> = fields.iter().map(|f| &*self.elements[*f].label).collect();
        let is_choice = |t: &str| choices.iter().any(|c| same(c, t));
        // A label is often around its box.
        if is_choice(&e.label) {
            return None;
        }
        let texts = self.inside(i).filter_map(|t| self.own_text(t));
        let mut texts = texts.filter(|t| !is_choice(t));
        let name = texts.next().unwrap_or_else(|| e.label.clone());
        let mut field = Field::new(i, &name, Takes::Tick);
        field.optional |= is_optional(&e.label);
        texts.for_each(|t| field.say(&t));
        self.boxes(&mut field, fields);
        field.group = Some(i);
        Some(field)
    }

    /// Makes `field` the question that the boxes `at` answer.
    fn boxes(&self, field: &mut Field, at: Vec<usize>) {
        let label = |i: &usize| tidy(&self.elements[*i].label).0;
        let on = |i: &&usize| matches!(self.elements[**i].value.as_deref(), Some("1" | "true"));
        let names = at.iter().map(label).collect();
        let ticked: Vec<String> = at.iter().filter(on).map(label).collect();
        field.holds = Some(ticked.join(", ")).filter(|t| !t.is_empty());
        field.takes = match self.elements[at[0]].role {
            Role::RadioButton => Takes::One(names),
            _ => Takes::Any(names),
        };
        field.at = at;
    }

    /// The field at `i`, if one is there.
    fn field(&self, i: usize) -> Option<Field> {
        let e = &self.elements[i];
        let takes = match &e.role {
            _ if e.is_secure() => Takes::Secret,
            Role::TextField | Role::TextArea => Takes::Text,
            Role::ComboBox | Role::PopUpButton => Takes::Entry,
            Role::CheckBox | Role::RadioButton => Takes::Tick,
            r if r.is_number_box() => Takes::Number,
            _ => return None,
        };
        let mut f = Field::new(i, &e.label, takes);
        if f.takes == Takes::Text {
            // What it shows while nothing is in it.
            for t in self.inside(i).map(|t| &self.elements[t].label) {
                f.optional |= is_optional(t);
                f.shape = f.shape.or_else(|| Notation::asked(t));
            }
        }
        let value = e.value.as_deref().map(str::trim).filter(|v| !v.is_empty());
        f.holds = match (&f.takes, value) {
            (Takes::Secret, _) => None,
            (Takes::Tick, on) => on.filter(|v| matches!(*v, "1" | "true")),
            (_, v) => v,
        }
        .map(str::to_string);
        Some(f)
    }

    fn items(&self, root: usize) -> Vec<Item> {
        let mut items = Vec::new();
        let Range { start: mut i, end } = self.inside(root);
        while i < end {
            let e = &self.elements[i];
            let after = self.inside(i).end;
            if let Some(takes) = self.date(i) {
                let mut f = Field::new(i, &e.label, takes);
                f.holds = self.date_is_set(i).then(|| "a date".into());
                f.order = self.order(i);
                items.push(Item::Field(f));
                i = after;
            } else if let Some(f) = self.question(i).or_else(|| self.field(i)) {
                items.push(Item::Field(f));
                i = after;
            } else if matches!(e.role, Role::Button | Role::MenuButton | Role::Heading) {
                items.push(Item::End((e.role != Role::Heading).then_some(i)));
                i = after;
            } else if matches!(e.role, Role::SearchField | Role::Link) {
                i = after;
            } else {
                items.extend(self.own_text(i).map(|t| Item::Said(i, t)));
                i += 1;
            }
        }
        items
    }

    /// Puts radio buttons together that nothing but their order does.
    fn together(&self, items: Vec<Item>) -> Vec<Item> {
        let mut out: Vec<Item> = Vec::new();
        let lone = |f: &Field| f.takes == Takes::Tick;
        let radio = |f: &Field| lone(f) && self.elements[f.at[0]].role == Role::RadioButton;
        let mut run: Option<usize> = None;
        for item in items {
            match item {
                Item::Field(f) if radio(&f) => match run.and_then(|r| out.get_mut(r)) {
                    Some(Item::Field(first)) => first.at.extend(f.at),
                    _ => {
                        run = Some(out.len());
                        out.push(Item::Field(f));
                    }
                },
                Item::Said(at, t) => {
                    // The names of the buttons are between them.
                    let of_one = |i: &Element| i.role == Role::RadioButton && same(&i.label, &t);
                    let near = at.saturating_sub(3)..self.elements.len().min(at + 4);
                    if !self.elements[near].iter().any(of_one) {
                        run = None;
                        out.push(Item::Said(at, t));
                    }
                }
                other => {
                    run = None;
                    out.push(other);
                }
            }
        }
        for item in &mut out {
            if let Item::Field(f) = item
                && radio(f)
            {
                let at = std::mem::take(&mut f.at);
                f.name.clear();
                self.boxes(f, at);
            }
        }
        out
    }

    /// Gives `last` those of the texts after it that are about it: each right
    /// below what is before it, or nearer to that than to what is next.
    fn explain(&self, last: &mut Field, texts: &[(usize, String)], next: Option<usize>) {
        let frame = |i: usize| self.elements[i].frame;
        let mut above = frame(*last.at.last().unwrap_or(&0));
        for (i, t) in texts {
            let here = frame(*i);
            let below = gap(above, here);
            // What is out of view can have its place at the edge: all of it the
            // same.
            let near = match next {
                Some(n) => below < gap(here, frame(n)) && below <= here.h * 2.0,
                None => below <= here.h * 0.6,
            };
            if !near {
                break;
            }
            last.say(t);
            above = here;
        }
    }
}

/// How much is between two things on the page, from top to bottom.
fn gap(a: Rect, b: Rect) -> f64 {
    (b.y - (a.y + a.h)).max(a.y - (b.y + b.h)).max(0.0)
}

/// The fields of the form in `root`, in the order of reading.
pub fn read(elements: &[Element], root: usize) -> Vec<Field> {
    let reader = Reader::new(elements);
    let items = reader.together(reader.items(root));
    let mut fields: Vec<Field> = Vec::new();
    // What was said since the last field, and whether that can be about it.
    let (mut said, mut about): (Vec<(usize, String)>, bool) = (Vec::new(), false);
    for item in items.into_iter().chain([Item::End(None)]) {
        if let Item::Said(i, t) = item {
            said.push((i, t));
            continue;
        }
        let mut before = std::mem::take(&mut said);
        let last = fields.last_mut().filter(|_| about);
        let mut f = match item {
            Item::Field(f) => f,
            Item::End(at) => {
                about = false;
                if let Some(last) = last {
                    reader.explain(last, &before, at);
                }
                continue;
            }
            Item::Said(..) => continue,
        };
        about = true;
        // Its name, and what follows that, are its own. A name that is not to
        // be read there is one for screen readers, and may be in other words.
        let named = !f.name.is_empty();
        let own = before.iter().rposition(|(_, t)| named && same(t, &f.name));
        let mut own = before.split_off(own.unwrap_or(before.len().saturating_sub(1)));
        if let (false, [(_, t), ..]) = (named, &own[..]) {
            let (name, must) = tidy(t);
            f.name = name;
            f.must |= must;
            f.optional |= is_optional(t);
            own.remove(0);
        }
        if let Some(last) = last {
            // A field without a caption can come after what is said of `last`.
            if own.first().is_some_and(|(_, t)| !same(t, &f.name)) && before.is_empty() {
                let at = Some(f.at[0]);
                let known = last.hint.len();
                reader.explain(last, &own[..1], at);
                if last.hint.len() > known {
                    own.remove(0);
                }
            }
            let next = own.first().map_or(f.at[0], |(i, _)| *i);
            reader.explain(last, &before, Some(next));
        }
        own.iter().for_each(|(_, t)| f.say(t));
        if matches!(f.takes, Takes::Text | Takes::Number) && asks_for_a_year(&f.name) {
            f.takes = Takes::Year;
        } else if f.takes == Takes::Text && asks_for_a_number(&f.name, &f.hint) {
            f.takes = Takes::Number;
        }
        fields.push(f);
    }
    // "DD/MM/YYYY" can also be said below the field.
    for f in &mut fields {
        if f.takes == Takes::Text && f.shape.is_some() && !f.asks_for_a_time() {
            f.takes = Takes::Day;
        } else if let Some(shape) = f.shape.take() {
            f.order = f.order.or(Some(shape.order));
        }
    }
    fields
}

// ------------------------------------------------------------------ asking

/// How an answer says that nobody can tell.
const BLANK: &str = "-";

/// The instructions for a form.
pub const SYSTEM: &str = "You fill in forms for a person. You get a text and the fields of a form. \
     Answer every field on a line of its own: its number, a colon and the answer. Take the answers \
     from the text alone, and copy names, numbers and addresses exactly. If the text does not say \
     it, answer -. For a number that has to be worked out, write the sum, for example \
     (12 - 9) + 4 * 2.";

impl Field {
    /// The question on a line, as number `n`. `alone`: there is no other. Small
    /// models then choose something nearly always, also if the text does not
    /// say it, unless that is one of the choices.
    fn told(&self, n: usize, alone: bool) -> String {
        let mut line = format!("{n}. {}", self.name);
        if !self.hint.is_empty() {
            line.push_str(&format!(" ({})", self.hint));
        }
        let takes = match &self.takes {
            Takes::Text | Takes::Entry | Takes::Secret => return line,
            Takes::Number => "a number".into(),
            Takes::Year => "which year, YYYY".into(),
            // Small models copy well, and they err as they turn "1 March 2027"
            // into digits.
            Takes::Day => "the date, as the text has it".into(),
            Takes::Month => "the month and the year, as the text has them".into(),
            Takes::Time => "HH:MM".into(),
            Takes::DayAndTime => "YYYY-MM-DD HH:MM".into(),
            Takes::Tick => "Yes / No".into(),
            Takes::One(of) => of.join(" / "),
            Takes::Any(of) => format!("any of {}", of.join(", ")),
        };
        match &self.takes {
            Takes::Tick | Takes::One(_) if alone => format!("{line}: {BLANK} / {takes}"),
            Takes::Any(_) if alone => format!("{line}: {BLANK} or {takes}"),
            _ => format!("{line}: {takes}"),
        }
    }

    /// The rule for its answers, in the notation of llama.cpp.
    fn rule(&self) -> String {
        let one = |of: &[String]| {
            let all: Vec<String> = of.iter().map(|c| literal(c)).collect();
            format!("({})", all.join(" | "))
        };
        let blank = literal(BLANK);
        match &self.takes {
            Takes::Text | Takes::Entry | Takes::Secret => "line".into(),
            Takes::Number => "sum".into(),
            Takes::Year => "year".into(),
            Takes::Day | Takes::Month => "words".into(),
            Takes::Time => "time".into(),
            Takes::DayAndTime => format!("(date \" \" clock | {blank})"),
            Takes::Tick => format!("(\"Yes\" | \"No\" | {blank})"),
            Takes::One(of) => format!("({} | {blank})", one(of)),
            Takes::Any(of) => {
                let one = one(of);
                format!("({one} (\", \" {one})* | {blank})")
            }
        }
    }
}

const RULES: &str = r#"
line ::= [^\n]{1,300}
words ::= [^\n]{1,40}
n ::= [0-9]{1,9} ("." [0-9]{1,2})?
term ::= n | "(" n " " [-+*] " " n ")"
sum ::= term (" " [-+*] " " term){0,6} | "-"
year ::= [0-9]{4} | "-"
date ::= [0-9]{4} "-" [0-9]{2} "-" [0-9]{2}
clock ::= [0-9]{2} ":" [0-9]{2}
time ::= clock | "-"
"#;

fn literal(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The question about `fields`, for a text that says what goes in them.
pub fn question(text: &str, fields: &[&Field]) -> String {
    let alone = fields.len() == 1;
    let fields = (1..).zip(fields).map(|(n, f)| f.told(n, alone));
    let fields: Vec<String> = fields.collect();
    format!("Text:\n{text}\n\nFields:\n{}", fields.join("\n"))
}

/// What the answer to [`question`] can look like: a line for each field, and
/// nothing that it does not take.
pub fn grammar(fields: &[&Field]) -> String {
    let line = |(n, f): (usize, &&Field)| format!("\"{n}: \" {}", f.rule());
    let lines: Vec<String> = (1..).zip(fields).map(line).collect();
    format!("root ::= {}{RULES}", lines.join(" \"\\n\" "))
}

/// A form about nobody, as long as most, and the text for it.
pub fn sample() -> (String, Vec<Field>) {
    let mut text = String::from("Letter\nJane Doe\nSpringfield\njane@example.com\n");
    for (n, what) in ["garden", "kitchen", "cellar", "attic", "garage"]
        .iter()
        .cycle()
        .take(20)
        .enumerate()
    {
        text.push_str(&format!(
            "{}. On {} May 2027 we look at the {what} and write down what is there.\n",
            n + 1,
            n + 1
        ));
    }
    let kinds = [
        "Name",
        "Town",
        "Email",
        "First day",
        "How many days",
        "Room",
    ];
    let fields = (1..=12).zip(kinds.iter().cycle()).map(|(n, name)| {
        let takes = match *name {
            "First day" => Takes::Day,
            "How many days" => Takes::Number,
            "Room" => Takes::One(vec!["Garden".into(), "Kitchen".into()]),
            _ => Takes::Text,
        };
        Field::new(n, &format!("{name} {n}"), takes)
    });
    (text, fields.collect())
}

/// A line of the answer: which field, and what goes there. `None` for the
/// latter: nobody can tell.
pub fn answer(line: &str) -> Option<(usize, Option<&str>)> {
    let (n, said) = line.trim().split_once([':', '.'])?;
    let said = said.trim();
    let blank = said.is_empty() || said == BLANK;
    Some((n.trim().parse().ok()?, (!blank).then_some(said)))
}

/// Whether `said` is a number that `text` has, written in another way: 1240 for
/// "$1,240".
fn has_number(text: &str, said: &str) -> bool {
    let bare = |s: &str| {
        let digits: String = s.chars().filter(|c| !matches!(c, ',' | '\'')).collect();
        digits
            .trim_matches(|c: char| !c.is_ascii_digit())
            .to_string()
    };
    let is_one = |s: &str| s.len() > 3 && s.chars().all(|c| c.is_ascii_digit() || c == '.');
    let said = said.trim();
    is_one(&bare(said))
        && said.chars().all(|c| !c.is_alphabetic())
        && text.split_whitespace().any(|w| bare(w) == bare(said))
}

/// What to write in `field` for `said`, or `None` if `text` does not say that.
/// A name or a date that is in no text has been made up. `today`: as
/// "Tuesday, December 29, 2026".
pub fn wanted(field: &Field, said: &str, text: &str, today: Option<&str>) -> Option<String> {
    let all = format!(" {} ", label_key(text));
    let known = |said: &str| {
        let key = label_key(said);
        !key.is_empty() && all.contains(&format!(" {key} ")) || has_number(text, said)
    };
    match field.takes {
        Takes::Number => worked_out(said),
        Takes::Text => {
            let said = one_line(said, usize::MAX);
            // A field for a number looks like any other here, and it takes no
            // "six". Nor does it take the sum that a model wrote for it.
            let in_words = format!(" {} ", label_key(&field.name)).contains(" words ");
            if let Some(n) = days::counted(&said).filter(|_| known(&said) && !in_words) {
                return Some(n.to_string());
            }
            let sum = worked_out(&said).filter(|v| *v != said && !v.starts_with(['-', '0']));
            if let Some(value) = sum.filter(|_| !known(&said) && has_all_numbers(text, &said)) {
                return Some(value);
            }
            // "penicillin and walnuts", for "to penicillin and to walnuts".
            let each = || {
                let parts = said.split([',', ';']).flat_map(|p| p.split(" and "));
                let mut parts = parts.map(|p| p.trim()).filter(|p| !p.is_empty());
                parts.all(|p| known(p.strip_prefix("and ").unwrap_or(p)))
            };
            (known(&said) || !label_key(&said).is_empty() && each()).then_some(said)
        }
        Takes::Year => known(said).then(|| one_line(said, usize::MAX)),
        Takes::Day => {
            let has = days::written(text);
            let date = match days::written(said)[..] {
                // Of "4/5/1988" the rest of the text may tell.
                [] => days::written(&format!("{text} {said}"))
                    .get(has.len())
                    .copied(),
                [first, ..] => Some(first),
            };
            // "12 November 2026", for "12 to 14 November 2026".
            let words = || said.split_whitespace().all(known);
            let date = date.filter(|d| has.contains(d) || words());
            let order = field.shape.map(|s| s.order).or(field.order);
            let in_order = || days::in_order(said, order?).filter(|_| known(said));
            // "Next Monday" and "1 March" are days to come, but no birthdays.
            let coming = || {
                let today = today.filter(|_| !field.is_of_birth() && known(said))?;
                let day = days::one(said, Day::read(today)?, order, field.is_past())?;
                Some((day.year, day.month as u32 + 1, day.day))
            };
            let (y, m, d) = date.or_else(in_order).or_else(coming)?;
            Some(match field.shape {
                Some(shape) => shape.digits(y, m, d),
                None => format!("{y}-{m:02}-{d:02}"),
            })
        }
        Takes::Month => {
            let has = days::written_months(text);
            let mut said = days::written_months(said).into_iter();
            let (y, m) = said.find(|m| has.contains(m))?;
            Some(format!("{y}-{m:02}"))
        }
        _ => Some(said.to_string()),
    }
}

/// `said`, and what it leaves out of the list that it is from, as in "Skills:
/// Baking, Excel, Welding". Asked about little else, the small model leaves out
/// one of three now and then. `None`: it is all there, or it may be meant so.
/// `asks`: what the user wants, which the small model does not know.
pub fn all_of_its_list(field: &Field, said: &str, text: &str, asks: &str) -> Option<String> {
    let Takes::Any(of) = &field.takes else {
        return None;
    };
    // "But do not tick Welding."
    let asks = format!(" {} ", label_key(asks));
    let mut names = of.iter().chain([&field.name]).map(|n| label_key(n));
    if names.any(|n| asks.contains(&format!(" {n} "))) {
        return None;
    }
    // "Choose up to two."
    let asks = format!("{} {}", field.name, field.hint);
    let mut words = asks.split(|c: char| !c.is_alphanumeric());
    if words.any(|w| days::counted(w).is_some() || w.parse::<u32>().is_ok()) {
        return None;
    }
    // What the text says again may be what is chosen of the list, or what is
    // not: "all but Excel".
    let words = label_key(text);
    let words: Vec<&str> = words.split(' ').collect();
    let is_said_once = |n: &usize| {
        let name = label_key(&of[*n]);
        let name: Vec<&str> = name.split(' ').collect();
        words.windows(name.len()).filter(|w| *w == name).count() == 1
    };
    let chosen = chosen(of, said);
    let left_out = lists(of, text).find_map(|list| {
        let is_from_it = !chosen.is_empty() && chosen.iter().all(|n| list.contains(n));
        let more: Vec<usize> = list.into_iter().filter(|n| !chosen.contains(n)).collect();
        // With half of it or less, it may be a list to choose from.
        let is_most = (1..chosen.len()).contains(&more.len());
        (is_from_it && is_most).then_some(more)
    })?;
    if !chosen.iter().any(is_said_once) || !left_out.iter().all(is_said_once) {
        return None;
    }
    let all = of.iter().enumerate();
    let all = all.filter(|(n, _)| chosen.contains(n) || left_out.contains(n));
    let all: Vec<&str> = all.map(|(_, name)| &**name).collect();
    Some(all.join(", "))
}

/// Which of the choices are in each list of `text`. A list is on one line, with
/// or without a name before it. What is below each other may be a table, and
/// not all of it meant.
fn lists<'a>(of: &'a [String], text: &'a str) -> impl Iterator<Item = Vec<usize>> + 'a {
    let one = |s: &str| {
        let s = s.trim().to_lowercase();
        of.iter().position(|c| c.to_lowercase() == s)
    };
    let choices = move |s: &str| -> Vec<usize> {
        let s = s.trim();
        let s = s.strip_prefix("and ").unwrap_or(s);
        let two = || {
            let (a, b) = s.split_once(" and ").or_else(|| s.split_once(" & "))?;
            Some(vec![one(a)?, one(b)?])
        };
        let one = one(s).map(|n| vec![n]);
        one.or_else(two).unwrap_or_default()
    };
    let sentences = text.lines().flat_map(|l| l.split(". "));
    sentences.map(move |s| {
        let list = s.rsplit_once(':').map_or(s, |(_, list)| list);
        let list = list.trim_start_matches(['-', '*', '•', ' ']);
        let list = list.trim_end_matches(['.', ' ']);
        let parts = list.split([',', ';', '·', '•', '|', '、', '，']);
        parts.flat_map(choices).collect()
    })
}

/// Whether the numbers of `sum` are all in `text`. Small ones may be there in
/// words, or be counted. A model can also work something out in its head, and
/// it does that badly.
pub fn has_all_numbers(text: &str, sum: &str) -> bool {
    let bare = |s: &str| {
        let digits: String = s.chars().filter(|c| *c != ',').collect();
        digits.parse::<f64>().ok()
    };
    let numbers = |s: &str| -> Vec<f64> {
        let parts = s.split(|c: char| !c.is_ascii_digit() && c != '.' && c != ',');
        let parts = parts.map(|p| p.trim_matches(['.', ',']));
        parts.filter_map(bare).collect()
    };
    let there = numbers(text);
    let small = |n: f64| n <= 12.0 && n.fract() == 0.0;
    let known = |n: f64| small(n) || there.iter().any(|t| (t - n).abs() < 0.001);
    numbers(sum).into_iter().all(known)
}

/// The value of a sum such as "(12 - 9) + 4 * 2". Two digits after the point
/// are enough for what people fill in.
fn worked_out(sum: &str) -> Option<String> {
    let mut rest = sum.trim();
    let value = added(&mut rest)?;
    if !rest.trim().is_empty() {
        return None;
    }
    let (whole, part) = (value / 100, (value % 100).abs());
    let sign = if value < 0 && whole == 0 { "-" } else { "" };
    Some(match part {
        0 => whole.to_string(),
        part => format!("{sign}{whole}.{part:02}"),
    })
}

/// Hundredths, as all numbers here.
fn added(rest: &mut &str) -> Option<i64> {
    let mut all = multiplied(rest)?;
    while let Some(op) = operator(rest, &['+', '-']) {
        let next = multiplied(rest)?;
        all = match op {
            '+' => all.checked_add(next)?,
            _ => all.checked_sub(next)?,
        };
    }
    Some(all)
}

fn multiplied(rest: &mut &str) -> Option<i64> {
    let mut all = number(rest)?;
    while operator(rest, &['*']).is_some() {
        all = all.checked_mul(number(rest)?)? / 100;
    }
    Some(all)
}

fn operator(rest: &mut &str, of: &[char]) -> Option<char> {
    let r = rest.trim_start();
    let op = r.chars().next().filter(|c| of.contains(c))?;
    *rest = &r[1..];
    Some(op)
}

fn number(rest: &mut &str) -> Option<i64> {
    if operator(rest, &['(']).is_some() {
        let inner = added(rest)?;
        return operator(rest, &[')']).map(|_| inner);
    }
    let r = rest.trim_start();
    let end = r.find(|c: char| !c.is_ascii_digit() && c != '.');
    let (n, after) = r.split_at(end.unwrap_or(r.len()));
    let (whole, part) = n.split_once('.').unwrap_or((n, ""));
    if part.len() > 2 {
        return None;
    }
    let whole: i64 = whole.parse().ok()?;
    let part: i64 = match part {
        "" => 0,
        p => format!("{p:0<2}").parse().ok()?,
    };
    *rest = after;
    whole.checked_mul(100)?.checked_add(part)
}

// ------------------------------------------------------------------ filling in

/// The steps that give `field` the value `want`. Boxes that are ticked and not
/// asked for stay as they are: somebody has ticked them.
pub fn steps(elements: &[Element], field: &Field, want: &str) -> Vec<Action> {
    let set = |i: usize, value: &str| Action::SetValue {
        target: named(&elements[i]),
        value: value.into(),
    };
    let on = |i: usize| matches!(elements[i].value.as_deref(), Some("1" | "true"));
    match &field.takes {
        Takes::Secret => Vec::new(),
        Takes::Tick => {
            let (at, yes) = (field.at[0], want == "Yes");
            let change = yes != on(at);
            change
                .then(|| set(at, if yes { "1" } else { "0" }))
                .into_iter()
                .collect()
        }
        // A list whose entries are known is still one element.
        Takes::One(of) if field.at.len() < of.len() => vec![set(field.at[0], want)],
        Takes::One(of) | Takes::Any(of) => {
            let chosen = chosen(of, want);
            let wanted = field.at.iter().enumerate();
            let wanted = wanted.filter(|(n, i)| chosen.contains(n) && !on(**i));
            wanted.map(|(_, i)| set(*i, "1")).collect()
        }
        _ => vec![set(field.at[0], want)],
    }
}

/// Which of the choices `want` names, with a comma between two. There can be
/// one in a choice as well.
fn chosen(of: &[String], want: &str) -> Vec<usize> {
    let mut rest = want;
    let mut all = Vec::new();
    while !rest.is_empty() {
        let fits = |c: &&(usize, &String)| {
            let after = rest.strip_prefix(c.1.as_str());
            after.is_some_and(|a| a.is_empty() || a.starts_with(", "))
        };
        let choices: Vec<(usize, &String)> = of.iter().enumerate().collect();
        let Some((n, name)) = choices.iter().filter(fits).max_by_key(|c| c.1.len()) else {
            break;
        };
        all.push(*n);
        rest = rest[name.len()..].trim_start_matches(", ");
    }
    all
}

#[cfg(test)]
pub(crate) mod tests;
