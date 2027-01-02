//! What a person said yes to stays done.
//!
//! An app that deletes a contact shows "Deleting 1 contact" for some seconds,
//! with a button "Cancel", and a page that sent a message "Message sent", with
//! "Undo". A small model pressed that button, right after the person had said
//! yes to the step, and then it told them that it was done. So what would take
//! such a step back is not shown to the planner for as long as it is there.
//!
//! It is shown if the request speaks of it. And so is "Cancel" in a dialog in
//! which something else can be chosen, as that asks a new question.

use std::sync::Arc;

use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role, Snapshot};

use super::been::silence;
use crate::planner::compact::upward;

/// What takes back a step that is done.
const UNDO: &[&str] = &[
    "undo",
    "deshacer",
    "rückgängig",
    "rückgängig machen",
    "desfazer",
    "ongedaan maken",
    "ångra",
    "cofnij",
    "geri al",
    "urungkan",
    "元に戻す",
    "取り消す",
    "撤销",
    "撤消",
    "復原",
    "실행 취소",
];
/// What stops one that is under way. In some languages it is the word for
/// "Undo", too.
const CANCEL: &[&str] = &[
    "cancel",
    "stop",
    "cancelar",
    "annuler",
    "abbrechen",
    "annulla",
    "annuleren",
    "avbryt",
    "anuluj",
    "iptal",
    "batal",
    "batalkan",
    "отмена",
    "отменить",
    "скасувати",
    "キャンセル",
    "取消",
    "취소",
];
/// How a request may ask for that.
const ASKS_TO_UNDO: &[&str] = &["undo", "take back", "take it back", "bring back", "restore"];
/// The words after "Undo" that say what: "Undo send", "Undo delete".
const WHAT: usize = 2;
/// How far something moves that stays where it is, in points.
const NEAR: f64 = 2.0;

/// The buttons that came up with a step that a person said yes to, and would
/// take it back.
#[derive(Default)]
pub(crate) struct Agreed {
    /// The screen that the person was asked about, until the next look.
    before: Option<Arc<Snapshot>>,
    /// What came up, as long as it is there.
    takes_back: Vec<(Role, String)>,
}

impl Agreed {
    /// A step was done that a person was asked about, on the screen `before`.
    pub fn done(&mut self, before: Option<Arc<Snapshot>>) {
        self.before = before;
    }

    /// The screen now, without what would take that step back.
    pub fn without_a_way_back(&mut self, screen: Arc<Snapshot>, request: &str) -> Arc<Snapshot> {
        let all = &screen.elements;
        let new = match self.before.take() {
            Some(before) => came_up(&before.elements, all, &label_key(request)),
            None => Vec::new(),
        };
        let is = |e: &Element, (role, label): &(Role, String)| e.role == *role && e.label == *label;
        self.takes_back.retain(|t| all.iter().any(|e| is(e, t)));
        let named = |i: &usize| (all[*i].role.clone(), all[*i].label.clone());
        self.takes_back.extend(new.iter().map(named));
        if self.takes_back.is_empty() {
            return screen;
        }
        let gone = |i: usize| self.takes_back.iter().any(|t| is(&all[i], t));
        let mut left = Snapshot::clone(&screen);
        for (i, e) in left.elements.iter_mut().enumerate() {
            // The text of a button may be a part of its own in it.
            let of_it = |a: usize| gone(a) && all[a].label == all[i].label;
            if upward(all, i).any(of_it) {
                silence(e);
            }
        }
        Arc::new(left)
    }
}

/// The numbers of what came up in `now` and takes a step back, unless the
/// `request` speaks of that.
fn came_up(before: &[Element], now: &[Element], request: &str) -> Vec<usize> {
    let speaks_of = |words: &str| has_words(request, words);
    let to_undo = ASKS_TO_UNDO.iter().any(|w| speaks_of(w));
    let takes_back = |i: usize| {
        let e = &now[i];
        let label = label_key(&e.label);
        let undoes = UNDO.iter().any(|w| is_to_undo(&label, &label_key(w)));
        let cancels = || CANCEL.iter().any(|w| label == label_key(w));
        e.role.is_activatable()
            && e.enabled
            && !speaks_of(&label)
            && (undoes && !to_undo || cancels() && !is_a_choice(now, i))
    };
    let was_there = |e: &Element| {
        before.iter().any(|b| {
            let (f, g) = (&b.frame, &e.frame);
            let near = (f.x - g.x).abs() <= NEAR && (f.y - g.y).abs() <= NEAR;
            b.role == e.role && b.label == e.label && near
        })
    };
    let all = 0..now.len();
    all.filter(|&i| takes_back(i) && !was_there(&now[i]))
        .collect()
}

/// "Undo", "Undo send".
fn is_to_undo(label: &str, word: &str) -> bool {
    let what = label.strip_prefix(word);
    what.is_some_and(|w| w.is_empty() || w.starts_with(' ') && w.split(' ').count() - 1 <= WHAT)
}

/// Are these words in the text, which is a [`label_key`] as well?
fn has_words(text: &str, words: &str) -> bool {
    !words.is_empty() && format!(" {text} ").contains(&format!(" {words} "))
}

/// Can something else be chosen in the dialog that `i` is in?
fn is_a_choice(all: &[Element], i: usize) -> bool {
    let Some(dialog) = upward(all, i).find(|a| all[*a].role == Role::Dialog) else {
        return false;
    };
    let other = |n: usize| {
        let e = &all[n];
        let button = e.role.is_activatable() && e.enabled && !e.label.is_empty();
        button && e.label != all[i].label && upward(all, n).any(|a| a == dialog)
    };
    (dialog..all.len()).any(other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use deskmage_core::geometry::Rect;
    use deskmage_core::snapshot::{AppContext, ElementSource};
    use deskmage_core::token::ElementToken;

    /// A screen with these parts, each in the one before it that is less far in.
    fn screen(parts: &[(usize, Role, &str)]) -> Arc<Snapshot> {
        let element = |(i, (depth, role, label)): (usize, &(usize, Role, &str))| Element {
            token: ElementToken::new(1, i as u32),
            source: ElementSource::Ax,
            role: role.clone(),
            label: (*label).into(),
            value: None,
            frame: Rect::new(0.0, 20.0 * i as f64, 100.0, 18.0),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent: (0..i)
                .rev()
                .find(|a| parts[*a].0 < *depth)
                .map(|a| a as u32),
            identity: i as u64 + 1,
        };
        Arc::new(Snapshot {
            generation: 1,
            apps: vec![(ElementSource::Ax, AppContext::default())],
            elements: parts.iter().enumerate().map(element).collect(),
        })
    }

    fn names(screen: &Snapshot) -> String {
        let all: Vec<&str> = screen.elements.iter().map(|e| &*e.label).collect();
        all.join("|")
    }

    fn contacts() -> Arc<Snapshot> {
        screen(&[
            (0, Role::Window, "Contacts"),
            (1, Role::Row, "Ben Okafor"),
            (1, Role::Row, "Maria Lopez"),
            (1, Role::MenuItem, "Delete Contact"),
        ])
    }

    const DELETE: &str = "delete Maria Lopez from my contacts";

    /// What is left of `now` after a step on the contacts that was agreed on.
    fn after(now: &[(usize, Role, &str)], request: &str) -> String {
        let mut agreed = Agreed::default();
        agreed.done(Some(contacts()));
        names(&agreed.without_a_way_back(screen(now), request))
    }

    #[test]
    fn what_was_agreed_on_is_not_taken_back() {
        let now = [
            (0, Role::Window, "Contacts"),
            (1, Role::Row, "Ben Okafor"),
            (1, Role::StaticText, "Deleting 1 contact"),
            (1, Role::Button, "Cancel"),
            (2, Role::StaticText, "Cancel"),
        ];
        let without = "Contacts|Ben Okafor|Deleting 1 contact||";
        assert_eq!(after(&now, DELETE), without);
        for label in [
            "Undo",
            "UNDO",
            "Undo Send",
            "Rückgängig machen",
            "Annuler",
            "取消",
        ] {
            let mut now = now.clone();
            (now[3].2, now[4].2) = (label, label);
            assert_eq!(after(&now, DELETE), without, "{label}");
        }
        // That is another matter.
        for label in ["Cancel my order", "Undo the last three steps", "Stop words"] {
            let mut now = now.clone();
            (now[3].2, now[4].2) = (label, label);
            assert!(after(&now, DELETE).ends_with(label), "{label}");
        }
    }

    #[test]
    fn it_is_gone_as_long_as_it_is_there() {
        let (before, now) = (
            contacts(),
            screen(&[
                (0, Role::Window, "Contacts"),
                (1, Role::Row, "Ben Okafor"),
                (1, Role::Button, "Undo"),
            ]),
        );
        let mut agreed = Agreed::default();
        // Nobody was asked about anything.
        let left = agreed.without_a_way_back(now.clone(), DELETE);
        assert!(Arc::ptr_eq(&left, &now));
        agreed.done(Some(before.clone()));
        for _ in 0..3 {
            let left = agreed.without_a_way_back(now.clone(), DELETE);
            assert_eq!(names(&left), "Contacts|Ben Okafor|");
        }
        // The next one that comes up is not about that step.
        let left = agreed.without_a_way_back(before.clone(), DELETE);
        assert!(Arc::ptr_eq(&left, &before));
        let left = agreed.without_a_way_back(now.clone(), DELETE);
        assert!(Arc::ptr_eq(&left, &now));
    }

    #[test]
    fn what_was_there_before_stays() {
        let bar = screen(&[
            (0, Role::Window, "Editor"),
            (1, Role::Button, "Undo"),
            (1, Role::Button, "Delete All"),
        ]);
        let mut agreed = Agreed::default();
        agreed.done(Some(bar.clone()));
        let left = agreed.without_a_way_back(bar.clone(), "delete everything");
        assert!(Arc::ptr_eq(&left, &bar));
    }

    #[test]
    fn a_request_to_undo_it_can_be_carried_out() {
        let now = [
            (0, Role::Window, "Mail"),
            (1, Role::StaticText, "Message sent"),
            (1, Role::Button, "Undo"),
        ];
        let left = after(&now, "send it, then undo that");
        assert_eq!(left, "Mail|Message sent|Undo");
        let left = after(&now, "delete the note and bring back the old one");
        assert_eq!(left, "Mail|Message sent|Undo");
        assert_eq!(after(&now, "cancel my order"), "Mail|Message sent|");
    }

    /// "Delete it for good?" is a question of its own.
    #[test]
    fn a_dialog_with_a_choice_stays_as_it_is() {
        let choice = [
            (0, Role::Window, "Contacts"),
            (1, Role::Dialog, "Delete it for good?"),
            (2, Role::Button, "Cancel"),
            (2, Role::Button, "Delete"),
        ];
        assert!(after(&choice, DELETE).ends_with("|Cancel|Delete"));
        // This one only waits.
        let waits = &choice[..3];
        assert!(after(waits, DELETE).ends_with("for good?|"));
    }
}
