//! What is on a page with a form, and is none of it: buttons that empty it or
//! open something, the search of the site, a newsletter. And which button ends
//! the form, if its name does not tell, as with "Dispatch request".
//!
//! Names cannot say all of that, so the order of things counts as well. A
//! newsletter has one field or two, and a button of its own. And a button
//! belongs to the field before it.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use deskmage_core::firewall::endings::{self, undoes};
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::firewall::{names_a_search, sends};
use deskmage_core::snapshot::{Element, Role};

use super::super::upward;
use super::form::{Field, Takes, is_a_field};
use super::{FIELDS, ending, onward};

/// What a newsletter is called, and what it has to tell.
const NEWS: &str = "\
    newsletter newsletters news updates subscribe neuigkeiten aktuelles abonnieren boletín \
    novedades suscríbete suscribirme suscribirse lettre infolettre nouveautés abonnez abonner \
    novidades novità notiziario nieuwsbrief nieuws biuletyn nowości nyhetsbrev";

/// What it asks for.
const MAIL: &str = "email mail correo courriel";

type Keys = LazyLock<HashSet<String>>;

static NEWS_WORDS: Keys = LazyLock::new(|| keys(NEWS));

/// What is looked up in the midst of a form, with a button for that.
static LOOKED_UP: Keys =
    LazyLock::new(|| keys("postcode postcodes postal zip address plz adresse postleitzahl"));

fn keys(words: &str) -> HashSet<String> {
    words.split_whitespace().map(label_key).collect()
}

fn has(said: &str, of: &HashSet<String>) -> bool {
    label_key(said).split(' ').any(|w| of.contains(w))
}

/// Whether a button called `label` can be the one that ends a form.
fn may_end(label: &str) -> bool {
    endings::may_end(label) && !onward::leads_on(label, true)
}

/// Whether a button called `label` can lead to a form: it does not end one, and
/// does nothing to one.
pub fn may_lead_to_one(label: &str) -> bool {
    !undoes(label) && !ending::ends(label) && !sends(label) && {
        let first = label_key(label);
        let first = first.split(' ').next().unwrap_or_default();
        // "Open the form", "See the form", "Next: the form"
        const TO_ONE: [&str; 6] = ["open", "see", "view", "show", "next", "back"];
        TO_ONE.contains(&first) || may_end(label)
    }
}

/// The page or the dialog that `i` is in.
fn page(elements: &[Element], i: usize) -> Option<usize> {
    upward(elements, i).find(|a| matches!(elements[*a].role, Role::WebArea | Role::Dialog))
}

/// Whether the element at `i` is `f`, or a part of it.
pub fn is_part_of(elements: &[Element], i: usize, f: &Field) -> bool {
    upward(elements, i).any(|a| f.at.contains(&a) || f.group == Some(a))
}

/// Whether the element at `i` is in a button, as the text of it is.
fn is_in_a_button(elements: &[Element], i: usize) -> bool {
    let mut around = upward(elements, i).skip(1);
    around.any(|a| elements[a].role == Role::Button)
}

/// Whether the button at `i` is that of a field for a code, and no end of the
/// form: "Apply" beside "Promo code".
pub fn is_of_a_code(elements: &[Element], i: usize) -> bool {
    static APPLIES: Keys =
        LazyLock::new(|| keys("apply redeem add use check activate validate ok"));
    static MONEY: Keys = LazyLock::new(|| {
        keys("promo promotion promotional coupon coupons voucher vouchers discount gift")
    });
    static CODE: Keys = LazyLock::new(|| keys("code codes"));
    /// What is between the field and its button: a caption, a group.
    const NEAR: usize = 4;
    let label = label_key(&elements[i].label);
    let mut words = label.split(' ');
    let is_plain = words.next().is_some_and(|w| has(w, &APPLIES));
    let is_plain = is_plain && words.all(|w| has(w, &MONEY) || has(w, &CODE));
    if !is_plain || elements[i].role != Role::Button {
        return false;
    }
    let before = (0..i).rev().take(NEAR);
    let Some(field) = before.clone().find(|b| is_a_field(&elements[*b].role)) else {
        return false;
    };
    let caption = field.checked_sub(1).map(|c| &elements[c]);
    let caption = caption.filter(|c| c.role == Role::StaticText);
    let names = [Some(&elements[field]), caption];
    let is = |words: &Keys| names.iter().flatten().any(|e| has(&e.label, words));
    // A form to apply for a job can end with "Referral code" and "Apply".
    let ends_later = || {
        let mut later = elements[i + 1..].iter().filter(|e| e.role == Role::Button);
        later.any(|e| ending::ends(&e.label) || sends(&e.label))
    };
    is(&MONEY) || is(&CODE) && ends_later()
}

/// For each element, whether a button there is one of the form with `fields`, and
/// not that of another field. None of them is in view once the form was scrolled
/// on. Then it is another's if that is right before it.
pub fn theirs(elements: &[Element], fields: &[Field]) -> Vec<bool> {
    let mut pages: Vec<Option<usize>> = Vec::with_capacity(elements.len());
    // What came last in each page that tells.
    let mut last: HashMap<Option<usize>, bool> = HashMap::new();
    let mut all = Vec::with_capacity(elements.len());
    for (i, e) in elements.iter().enumerate() {
        let here = match e.role {
            Role::WebArea | Role::Dialog => Some(i),
            _ => {
                let around = e.parent.and_then(|p| pages.get(p as usize));
                around.copied().flatten()
            }
        };
        pages.push(here);
        all.push(last.get(&here).copied().unwrap_or(true));
        if is_a_field(&e.role) {
            last.insert(here, fields.iter().any(|f| is_part_of(elements, i, f)));
        } else if fields.is_empty() && matches!(e.role, Role::Heading | Role::Button | Role::Link) {
            last.insert(here, true);
        }
    }
    all
}

/// The button that ends the form with `fields`, by where it is: right after
/// them, or the only one there is if none of them is in view. `None`: there is
/// none, or it could be one of two.
pub fn end<'a>(elements: &'a [Element], fields: &[Field]) -> Option<&'a Element> {
    let last = fields.iter().flat_map(|f| f.at.iter().copied()).max();
    let first = || elements.iter().position(|e| e.role == Role::WebArea);
    let from = last.or_else(first)?;
    let here = match last {
        Some(_) => page(elements, from),
        None => Some(from),
    };
    let after = (from + 1..elements.len()).filter(|i| page(elements, *i) == here);
    let after = after.filter(|i| !is_in_a_button(elements, *i));
    let mut found = None;
    // Whether anything but buttons came after that.
    let mut is_apart = false;
    let of_the_form = theirs(elements, fields);
    for i in after {
        let e = &elements[i];
        match &e.role {
            _ if fields.iter().any(|f| is_part_of(elements, i, f)) => {}
            Role::Heading if last.is_some() => break,
            r if is_a_field(r) && last.is_some() => break,
            Role::Button if !e.enabled || !of_the_form[i] || is_of_a_code(elements, i) => {}
            Role::Button if sends(&e.label) => return Some(e),
            Role::Button if may_end(&e.label) => match found {
                None => (found, is_apart) = (Some(e), false),
                Some(_) if is_apart && last.is_some() => {}
                Some(_) => return None,
            },
            Role::Button => {}
            _ => is_apart = true,
        }
    }
    found
}

/// Fields of a page, and the button that ends them.
#[derive(Default)]
struct Part {
    /// Which of the fields they are.
    fields: Vec<usize>,
    button: Option<usize>,
    /// That button sends something by its name.
    is_sent: bool,
    /// The headings around them, and the texts.
    headings: String,
    texts: String,
}

impl Part {
    /// Whether it is none of the form. `most`: so many fields has the largest
    /// part of the page.
    fn is_beside(&self, elements: &[Element], fields: &[Field], most: usize) -> bool {
        static ADDRESS: Keys = LazyLock::new(|| keys(MAIL));
        let is_a_line = |f: &&Field| {
            let role = f.at.first().map(|i| &elements[*i].role);
            role == Some(&Role::TextField) && matches!(f.takes, Takes::Text | Takes::Number)
        };
        let its: Vec<&Field> = self.fields.iter().map(|n| &fields[*n]).collect();
        if its.len() > 2 || !its.iter().all(is_a_line) {
            return false;
        }
        let button = self.button.map_or("", |b| &elements[b].label);
        let is_lone = its.len() == 1;
        let is_a_search = is_lone && (names_a_search(&its[0].name) || names_a_search(button));
        let takes_mail =
            |f: &&Field| has(&f.name, &ADDRESS) || has(&f.hint, &ADDRESS) || f.hint.contains('@');
        let is_large = most >= FIELDS;
        let tells_news = || {
            has(button, &NEWS_WORDS)
                || has(&self.headings, &NEWS_WORDS)
                || its.iter().any(|f| has(&f.name, &NEWS_WORDS))
                || is_large && has(&self.texts, &NEWS_WORDS)
        };
        let is_of_news = !button.is_empty() && its.iter().any(takes_mail) && tells_news();
        is_a_search || is_of_news || is_large && is_lone && self.is_sent
    }
}

/// Those of `fields` that are where most of them are: a page can open a dialog of
/// its own beside the form, or have the form in one.
fn of_one_dialog(elements: &[Element], fields: Vec<Field>) -> Vec<Field> {
    let dialog = |f: &Field| {
        let mut around = upward(elements, *f.at.first()?);
        around.find(|a| elements[*a].role == Role::Dialog)
    };
    let of: Vec<Option<usize>> = fields.iter().map(dialog).collect();
    // What one may tick counts last: that is all there is in one about cookies.
    let count = |d: &Option<usize>| {
        let all = || fields.iter().zip(&of).filter(|(_, o)| *o == d);
        let more = all().filter(|(f, _)| f.takes != Takes::Tick);
        (more.count(), all().count())
    };
    // The first of them, if two have as many.
    let Some(most) = of.iter().rev().max_by_key(|d| count(d)) else {
        return fields;
    };
    let all = fields.into_iter().zip(&of);
    all.filter(|(_, d)| *d == most).map(|(f, _)| f).collect()
}

/// `fields`, without the search of the site, a newsletter, and whatever else
/// has one field and a button of its own.
pub fn without(elements: &[Element], fields: Vec<Field>) -> Vec<Field> {
    let fields = of_one_dialog(elements, fields);
    let parts = parts(elements, &fields);
    let most = parts.iter().map(|p| p.fields.len()).max().unwrap_or(0);
    let beside = parts
        .iter()
        .filter(|p| p.is_beside(elements, &fields, most));
    let mut beside: HashSet<usize> = beside.flat_map(|p| p.fields.iter().copied()).collect();
    // A search at the top of the page can do without a button.
    for (n, two) in fields.windows(2).enumerate() {
        let (at, next) = (two[0].at[0], two[1].at[0].max(two[0].at[0]));
        let is_apart = elements[at..next].iter().any(|e| e.role == Role::Heading);
        if is_apart && elements[at].role == Role::TextField && names_a_search(&two[0].name) {
            beside.insert(n);
        }
    }
    let all = fields.into_iter().enumerate();
    all.filter(|(n, _)| !beside.contains(n))
        .map(|(_, f)| f)
        .collect()
}

/// The parts of the page that `fields` are in. Each ends with its button.
fn parts(elements: &[Element], fields: &[Field]) -> Vec<Part> {
    let Some(first) = fields.first().and_then(|f| f.at.first()) else {
        return Vec::new();
    };
    let here = page(elements, *first);
    let (mut parts, mut part) = (Vec::new(), Part::default());
    // What may end the part, unless another field comes.
    let mut last: Option<usize> = None;
    let all = (here.map_or(0, |h| h + 1)..elements.len()).filter(|i| page(elements, *i) == here);
    for i in all.filter(|i| !is_in_a_button(elements, *i)) {
        let e = &elements[i];
        if let Some(n) = fields.iter().position(|f| f.at.first() == Some(&i)) {
            part.fields.push(n);
            last = None;
            continue;
        }
        if fields.iter().any(|f| is_part_of(elements, i, f)) {
            continue;
        }
        let mut close = |part: &mut Part, button: usize, is_sent: bool| {
            (part.button, part.is_sent) = (Some(button), is_sent);
            parts.push(std::mem::take(part));
        };
        match e.role {
            Role::Button if part.fields.is_empty() => part = Part::default(),
            Role::Button if is_of_a_code(elements, i) => {}
            // "Send code" is about the field before it, and not the end.
            Role::Button if has(&e.label, &HashSet::from(["code".into()])) => {}
            Role::Button if names_a_search(&e.label) => {
                // "Postcode" and "Find address" are a part of an address, which
                // goes on right after them. A shop is looked for so, too, above
                // the heading of the form.
                let its = part.fields.last().map_or("", |n| &*fields[*n].name);
                let mut next = elements[i + 1..].iter().map(|e| &e.role);
                let next = next.find(|r| is_a_field(r) || **r == Role::Heading);
                let goes_on = next.is_some_and(|r| *r != Role::Heading);
                if !(goes_on && has(its, &LOOKED_UP)) {
                    close(&mut part, i, false);
                }
            }
            Role::Button if ending::ends(&e.label) || sends(&e.label) => {
                close(&mut part, i, !ending::saves(&e.label));
                last = None;
            }
            Role::Button if last.is_none() && may_end(&e.label) => last = Some(i),
            Role::Heading => {
                if let Some(button) = last.take() {
                    close(&mut part, button, false);
                } else if has(&e.label, &NEWS_WORDS) && !part.fields.is_empty() {
                    // The button of the form may be out of view.
                    parts.push(std::mem::take(&mut part));
                }
                part.headings.push_str(&format!(" {}", e.label));
            }
            Role::StaticText | Role::Group => part.texts.push_str(&format!(" {}", e.label)),
            _ => {}
        }
    }
    part.button = last;
    parts.push(part);
    parts.retain(|p| !p.fields.is_empty());
    parts
}
