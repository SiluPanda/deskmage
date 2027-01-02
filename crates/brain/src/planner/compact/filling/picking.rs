//! Lists and calendars that a page has made by itself.
//!
//! A list of the system is set, and shows what it holds. One that the page has
//! made is opened first, by its button or by what is typed into it, and then an
//! entry of it is pressed. Until that is done nothing else is: the next step
//! could close it. What its entries are shows only once it is open, so the model
//! may have to be asked again.
//!
//! How to find a day in a calendar of a page is another matter. The model that
//! goes step by step does that, and the form goes on once it is closed.

use super::*;
use crate::task::days::Order;

/// What can have been offered in so many milliseconds, is.
const OFFERED_WITHIN_MS: u32 = 500;
/// So many turns may go into one calendar.
const LOOKS: u32 = 8;

/// A list that was opened a step ago.
#[derive(Clone, Debug)]
pub struct Picking {
    field: Field,
    key: String,
    /// What is to be chosen.
    want: String,
    /// The button that opens it. `None`: one types into it.
    button: Option<String>,
    /// What there was before.
    before: Vec<(Role, String)>,
    has_waited: bool,
    /// The model was asked about its entries.
    has_asked: bool,
}

/// A calendar that the model finds its way in.
#[derive(Clone, Debug)]
pub struct Looking {
    key: String,
    /// What opens it.
    button: String,
    turns: u32,
    /// The day, and the buttons that were there before.
    want: String,
    order: Order,
    others: Vec<String>,
}

/// How likely `e` is an entry of a list: 0 is the most. `None`: it is none.
fn rank(e: &Element) -> Option<u8> {
    let rank = match e.role {
        Role::Row | Role::MenuItem | Role::RadioButton => 0,
        Role::Cell | Role::CheckBox | Role::Button | Role::Link => 1,
        // A page can make them of anything.
        Role::StaticText | Role::Group => 2,
        _ => return None,
    };
    let says = e.label.chars().any(char::is_alphanumeric);
    (e.enabled && says).then_some(rank)
}

fn on_screen(elements: &[Element]) -> Vec<(Role, String)> {
    let all = elements.iter().filter(|e| rank(e).is_some());
    all.map(|e| (e.role.clone(), e.label.clone())).collect()
}

/// Whether a calendar is open: most days of a month can be pressed.
fn is_a_month(elements: &[Element]) -> bool {
    const MOST: usize = 20;
    let is_a_day = |e: &&Element| {
        let can = matches!(
            e.role,
            Role::Button | Role::Cell | Role::Row | Role::Link | Role::RadioButton
        );
        let key = label_key(&e.label);
        let number = |w: &str| w.parse::<u32>().is_ok_and(|n| (1..=31).contains(&n));
        can && key.split(' ').any(number)
    };
    elements.iter().filter(is_a_day).count() >= MOST
}

impl Picking {
    /// The entries that came with it, the likeliest kind alone.
    fn entries<'a>(&self, elements: &'a [Element]) -> Vec<&'a Element> {
        let mut before = self.before.clone();
        let is_new = |e: &&Element| {
            let was = before
                .iter()
                .position(|(r, l)| *r == e.role && *l == e.label);
            was.map(|at| before.swap_remove(at)).is_none()
        };
        let all = elements.iter().filter(|e| rank(e).is_some());
        let new: Vec<&Element> = all.filter(is_new).collect();
        let first = new.iter().filter_map(|e| rank(e)).min();
        new.into_iter().filter(|e| rank(e) == first).collect()
    }

    /// The one of `entries` that is meant.
    fn meant<'a>(&self, entries: &[&'a Element]) -> Option<&'a Element> {
        let want = label_key(&self.want);
        let is = |e: &&&Element| label_key(&e.label) == want;
        if let Some(e) = entries.iter().find(is) {
            return Some(e);
        }
        let names: Vec<String> = entries.iter().map(|e| e.label.clone()).collect();
        let name = meant(&self.want, &names).or_else(|| {
            // "Physio" was typed, and one thing is offered for it. But "10" is not
            // the start of "100".
            let is_a_number = want.ends_with(|c: char| c.is_ascii_digit());
            let end = if is_a_number { " " } else { "" };
            let start = format!(" {want}{end}");
            let mut fits = names
                .iter()
                .filter(|n| format!(" {} ", label_key(n)).contains(&start));
            fits.next()
                .filter(|_| fits.next().is_none() && !want.is_empty())
                .map(|n| &**n)
        })?;
        entries.iter().find(|e| e.label == name).copied()
    }
}

impl Filling {
    /// Whether what goes in `f` opens a list first.
    pub(super) fn opens(&self, f: &Field) -> bool {
        f.by == By::List || self.suggests.contains(&key(f))
    }

    /// The step that opens the list of `f`. What is to be chosen there is known.
    pub(super) fn open(&mut self, elements: &[Element], f: &Field) -> Option<Next> {
        let id = key(f);
        let Some(Known::Write(want, tries)) = self.about(&id) else {
            return None;
        };
        *tries += 1;
        let want = want.clone();
        let steps = form::steps(elements, f, &want);
        let Some(step) = steps.into_iter().next() else {
            self.learn(f, Known::Set);
            return None;
        };
        let button = matches!(step, Action::Press { .. }).then(|| elements[f.at[0]].label.clone());
        self.picking = Some(Picking {
            field: f.clone(),
            key: id.clone(),
            want,
            button,
            before: on_screen(elements),
            has_waited: false,
            has_asked: false,
        });
        let said = json(&step);
        self.last = Some(id.clone());
        self.sent.push((step, id));
        Some(Next::Say(said))
    }

    /// What comes after a list was opened. `None`: that is done, or there was no
    /// such step, and all goes on.
    pub(super) fn pick(&mut self, elements: &[Element], hears: bool) -> Option<Next> {
        let mut list = self.picking.take()?;
        if hears {
            self.picking = Some(list);
            return Some(Next::Wait);
        }
        let known = self.about(&list.key).map(|known| known.clone());
        let none_fits = match known {
            Some(Known::Set) if !list.has_asked => false,
            Some(Known::Write(want, _)) if list.has_asked => {
                list.want = want;
                false
            }
            // None of its entries is what the text says.
            Some(Known::Unsaid) if list.has_asked => true,
            // It did not open.
            _ => return None,
        };
        let entries = list.entries(elements);
        if let Some(e) = list.meant(&entries).filter(|_| !none_fits) {
            let step = Action::Press { target: named(e) };
            let said = json(&step);
            if list.button.is_some() {
                self.seen.chosen.push(e.label.clone());
            }
            self.learn(&list.field, Known::Set);
            self.sent.push((step, list.key));
            return Some(Next::Say(said));
        }
        if entries.is_empty() && !list.has_waited && !none_fits {
            list.has_waited = true;
            self.picking = Some(list);
            return Some(Next::Say(json(&Action::WaitFor {
                any: vec![Condition::AxChanged(true)],
                all: Vec::new(),
                timeout_ms: OFFERED_WITHIN_MS,
            })));
        }
        if entries.is_empty() {
            // What was typed stays: the field may take any text.
            if list.button.is_some() {
                self.learn(&list.field, Known::Failed);
            }
            return None;
        }
        if list.has_asked || entries.iter().all(|e| rank(e) == Some(2)) {
            self.learn(&list.field, Known::Unsaid);
            // What was typed stays here, too.
            let button = list.button?;
            let mut all = elements.iter().filter(|e| e.label == button);
            let closes = all.find(|e| e.role.is_activatable());
            return closes.map(Self::press);
        }
        let mut names: Vec<String> = Vec::new();
        for e in entries {
            if !names.contains(&e.label) {
                names.push(e.label.clone());
            }
        }
        list.has_asked = true;
        self.learn(&list.field, Known::Choices(names.clone()));
        let mut f = list.field.clone();
        f.takes = Takes::One(names);
        self.picking = Some(list);
        self.how_long.clear();
        self.asked = vec![f];
        let text = self.text.clone().unwrap_or_default();
        Some(Next::Ask(vec![self.question(&text)]))
    }

    /// The button of `fields` that opens a calendar, if what goes there is known.
    /// Only what the request says itself is known to the model that looks for it.
    pub(super) fn look_for_a_day(&mut self, elements: &[Element], fields: &[Field]) -> bool {
        let is = |f: &&Field| f.by == By::Looking;
        let mut all = fields.iter().filter(is);
        let to_find = all.find(|f| matches!(self.about(&key(f)), Some(Known::Write(..))));
        let Some(f) = to_find else {
            return false;
        };
        if self.wish.text.is_none() {
            self.learn(f, Known::Failed);
            return false;
        }
        let Some(Known::Write(want, _)) = self.about(&key(f)).cloned() else {
            return false;
        };
        let buttons = elements.iter().filter(|e| e.role == Role::Button);
        self.looking = Some(Looking {
            key: key(f),
            button: elements[f.at[0]].label.clone(),
            turns: 0,
            want,
            order: f.shape.map_or(Order::YearMonthDay, |s| s.order),
            others: buttons.map(|e| e.label.clone()).collect(),
        });
        true
    }

    /// Whether the model still looks for a day in a calendar.
    pub(super) fn is_looking(&mut self, elements: &[Element]) -> bool {
        let Some(looking) = &mut self.looking else {
            return false;
        };
        let is_open = is_a_month(elements);
        let is_there = elements.iter().any(|e| e.label == looking.button);
        looking.turns += 1;
        if (is_open || is_there) && looking.turns <= LOOKS {
            return true;
        }
        let id = looking.key.clone();
        // The button shows a day now, and it may be another.
        let today = self.today.as_deref().and_then(Day::read);
        let day = |said: &str| {
            let whole = days::written(said).first().copied();
            whole.map(|(y, m, d)| (Some(y), m, d)).or_else(|| {
                let day = days::one(said, today?, None, false)?;
                Some((None, day.month as u32 + 1, day.day))
            })
        };
        let new = elements.iter().filter(|e| e.role == Role::Button);
        let new = new.filter(|e| !looking.others.contains(&e.label));
        let shown: Vec<_> = new.filter_map(|e| day(&e.label)).collect();
        let is_another = days::in_order(&looking.want, looking.order).is_some_and(|(y, m, d)| {
            let is = |(year, month, day): &(Option<u32>, u32, u32)| {
                (*month, *day) == (m, d) && year.is_none_or(|year| year == y)
            };
            !shown.is_empty() && !shown.iter().any(is)
        });
        let now = if is_open || is_there || is_another {
            Known::Failed
        } else {
            Known::Set
        };
        self.looking = None;
        let its = self.known.iter_mut().find(|(_, key, _)| *key == id);
        if let Some((name, _, known)) = its {
            *known = now;
            self.wrong.extend(is_another.then(|| name.clone()));
        }
        false
    }

    /// A number that is counted up may have stopped on the way: some pages miss a
    /// press that comes right after another.
    pub(super) fn count_again(&mut self, fields: &[Field]) {
        for f in fields.iter().filter(|f| f.by == By::Counting) {
            let id = key(f);
            if self.about(&id) != Some(&mut Known::Set) {
                continue;
            }
            let Some(at) = self.counted.iter().position(|(k, ..)| *k == id) else {
                continue;
            };
            let (_, want, tries) = self.counted.remove(at);
            if f.holds.as_deref() == Some(want.trim()) {
                continue;
            }
            if tries < TRIES {
                self.learn(f, Known::Write(want, tries));
            } else {
                self.learn(f, Known::Failed);
                self.wrong.push(f.name.clone());
            }
        }
    }
}
