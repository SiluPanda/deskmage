//! What a click goes to.
//!
//! The pointer does its work on what is on top at its place. That should be
//! the target of the step, for which it was judged and approved. It is, too,
//! if it is the text on it; or something that the target is a part of, as
//! not every app tells what is deepest. But a button in the target does
//! something of its own, and so does what lies over it: a dialog that came
//! up, a menu, another window of the same app.
//!
//! Which of these it is, the tree of the app tells: what holds the one, and
//! what holds the other.

use crate::platform::Holder;
use crate::snapshot::Role;

/// What a click at the place of a target goes to, of what its app has there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Under {
    /// The target, as far as the app tells.
    Target,
    /// Another control, in the target or around it.
    Control(Holder),
    /// Something that lies over it.
    Other(Holder),
}

/// Does a click on something of this role go to it, whatever it is made of?
pub fn takes_clicks(role: &Role) -> bool {
    role.is_activatable() || role.is_text_input() || *role == Role::Slider
}

/// Does it lie over the rest of its app, as a window, a dialog or a menu
/// does? Nothing goes through its empty parts either.
pub fn is_layer(role: &Role) -> bool {
    match role {
        Role::Window | Role::Dialog => true,
        Role::Other(name) => name == "menu" || name == "popover",
        _ => false,
    }
}

/// A window of its own, and not a menu of another one.
pub fn is_a_window(role: &Role) -> bool {
    matches!(role, Role::Window | Role::Dialog)
}

/// It goes as soon as the pointer does.
pub fn is_tooltip(role: &Role) -> bool {
    matches!(role, Role::Other(n) if n == "tooltip" || n == "helptag")
}

/// A tooltip, or a part of one.
pub fn in_tooltip(hit: &[Holder]) -> bool {
    hit.iter().any(|h| is_tooltip(&h.role))
}

fn is(a: &Holder, b: &Holder) -> bool {
    a.identity != 0 && a.identity == b.identity
}

/// `all`, up to the innermost window, dialog or menu. What a menu hangs from
/// (a file, a button) holds it, too, but the two do not lie in one plane.
fn in_its_layer(all: &[Holder]) -> &[Holder] {
    let layer = all.iter().position(|h| is_layer(&h.role));
    &all[..layer.map_or(all.len(), |l| l + 1)]
}

/// What a click goes to where the app has `hit`, if it is meant for `target`.
/// Each is the element, then what holds it, from the inside out.
pub fn under(hit: &[Holder], target: &[Holder]) -> Under {
    let Some(t) = target.first() else {
        return Under::Target;
    };
    let (whole, hit, own) = (hit, in_its_layer(hit), in_its_layer(target));
    if let Some(at) = hit.iter().position(|h| is(h, t)) {
        // An open folder of a tree has the files in it: they are not it.
        let nested = |h: &&Holder| h.role == Role::Row && t.role == Role::Row;
        if let Some(row) = hit[..at].iter().find(nested) {
            return Under::Other(row.clone());
        }
        // A box to choose from has a field in it, and that is the box, too.
        let same = |h: &Holder| h.role.is_text_input() && t.role.is_text_input();
        let mut inside = hit[..at].iter();
        return match inside.find(|h| takes_clicks(&h.role) && !same(h)) {
            Some(c) => Under::Control(c.clone()),
            None => part_of(t, &hit[at + 1..]),
        };
    }
    let holds = |h: &Holder| own.iter().any(|t| is(t, h));
    let listed = |h: &Holder| matches!(h.role, Role::Row | Role::Cell);
    let over = match hit.iter().find(|h| takes_clicks(&h.role) || listed(h)) {
        // Not every app tells what is deepest. And in a row it is the same
        // where one clicks.
        Some(h) if holds(h) || listed(h) && in_one_row(hit, own) => None,
        // What lies there and takes no click does no harm, but if it is of
        // a dialog, say, the click ends there.
        None => layer_over(whole, target),
        over => over,
    };
    match over {
        Some(h) => Under::Other(h.clone()),
        None => part_of(t, &own[1..]),
    }
}

/// Are the two in the same row?
fn in_one_row(hit: &[Holder], target: &[Holder]) -> bool {
    let row = |all: &[Holder]| all.iter().find(|h| h.role == Role::Row).cloned();
    matches!((row(hit), row(target)), (Some(a), Some(b)) if is(&a, &b))
}

/// The window, dialog or menu that `hit` is of, if the target is not in it.
fn layer_over<'a>(hit: &'a [Holder], target: &[Holder]) -> Option<&'a Holder> {
    let known = |h: &Holder| is_layer(&h.role) && h.identity != 0;
    let at = hit.iter().position(known)?;
    let (first, of, beyond) = (hit.first()?, &hit[at], &hit[at + 1..]);
    let own = target.iter().find(|h| known(h));
    let in_target = |h: &Holder| target.iter().any(|t| is(t, h));
    if own.is_some_and(|own| is(own, of)) {
        None
    } else if in_target(of) {
        // The dialog that the target is in is not there any more, but for an
        // app that tells no more than its window.
        (!is(first, of)).then_some(first)
    } else {
        // Where the target is, has to be known, too: in another window or
        // dialog, or right in the page that has this one.
        (own.is_some() || beyond.iter().any(in_target)).then_some(of)
    }
}

/// A click on `t`, if nothing is over it: it goes to the button whose text
/// `t` is. (To GTK 3 all of a page is a part of its tab, and a text a part of
/// its field: these are left out, and do no harm.)
fn part_of(t: &Holder, holders: &[Holder]) -> Under {
    if takes_clicks(&t.role) || is_layer(&t.role) {
        return Under::Target;
    }
    let pressed = |h: &&Holder| h.role.is_activatable() && h.role != Role::Tab;
    match holders.iter().find(pressed) {
        Some(c) => Under::Control(c.clone()),
        None => Under::Target,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::NativeHandle;

    fn all(what: &[(u64, Role)]) -> Vec<Holder> {
        let holder = |(id, role): &(u64, Role)| Holder {
            handle: NativeHandle(*id),
            identity: *id,
            role: role.clone(),
        };
        what.iter().map(holder).collect()
    }

    /// What a click goes to, by its identity: 0 is the target.
    fn gets(hit: &[(u64, Role)], target: &[(u64, Role)]) -> (&'static str, u64) {
        match under(&all(hit), &all(target)) {
            Under::Target => ("target", 0),
            Under::Control(h) => ("control", h.identity),
            Under::Other(h) => ("other", h.identity),
        }
    }

    fn other(name: &str) -> Role {
        Role::Other(name.into())
    }

    const WINDOW: (u64, Role) = (1, Role::Window);

    /// The middle of a folder that is open in a tree is one of its files.
    #[test]
    fn a_file_is_not_the_folder_it_is_in() {
        let folder = [(5, Role::Row), (4, Role::List), WINDOW];
        let name = [
            (9, Role::StaticText),
            (5, Role::Row),
            (4, Role::List),
            WINDOW,
        ];
        let mut file = vec![(8, Role::StaticText), (7, Role::Row), (6, Role::Group)];
        file.extend(folder.clone());
        assert_eq!(gets(&name, &folder), ("target", 0));
        assert_eq!(gets(&file, &folder), ("other", 7));
        assert_eq!(gets(&file, &file[1..]), ("target", 0));
    }

    #[test]
    fn the_text_on_a_button_is_the_button() {
        let button = [(5, Role::Button), WINDOW];
        let text = [(6, Role::StaticText), (5, Role::Button), WINDOW];
        assert_eq!(gets(&button, &button), ("target", 0));
        assert_eq!(gets(&text, &button), ("target", 0));
        // Asked for the text, it is the button that is pressed.
        assert_eq!(gets(&text, &text), ("control", 5));
        assert_eq!(gets(&button, &text), ("control", 5));
        // An app that tells less, down to its window only.
        assert_eq!(gets(&[WINDOW], &button), ("target", 0));
        let picture = [(7, Role::Image), (8, Role::Group), WINDOW];
        assert_eq!(gets(&picture, &button), ("target", 0));
    }

    #[test]
    fn a_button_in_the_target_is_another_control() {
        let bar = [(4, Role::Group), WINDOW];
        let button = [(5, Role::Button), (4, Role::Group), WINDOW];
        assert_eq!(gets(&button, &bar), ("control", 5));
        let text = [
            (6, Role::StaticText),
            (5, Role::Button),
            (4, Role::Group),
            WINDOW,
        ];
        assert_eq!(gets(&text, &bar), ("control", 5));
        let link = [(4, Role::Link), WINDOW];
        let in_link = [(5, Role::Button), (4, Role::Link), WINDOW];
        assert_eq!(gets(&in_link, &link), ("control", 5));
        // The field of a box to choose from is the box.
        let combo = [(4, Role::ComboBox), WINDOW];
        let field = [(5, Role::TextField), (4, Role::ComboBox), WINDOW];
        assert_eq!(gets(&field, &combo), ("target", 0));
    }

    #[test]
    fn a_dialog_or_a_window_over_the_target_is_something_else() {
        let button = [(5, Role::Button), (4, Role::Group), WINDOW];
        let delete = [(9, Role::Button), (8, Role::Window)];
        let its_text = [(10, Role::StaticText), (9, Role::Button), (8, Role::Window)];
        assert_eq!(gets(&delete, &button), ("other", 9));
        assert_eq!(gets(&its_text, &button), ("other", 9));
        // Its empty parts take the click, too: of a window, a sheet, a menu.
        for (id, role) in [
            (8, Role::Window),
            (12, Role::Dialog),
            (13, other("menu")),
            (14, other("popover")),
        ] {
            let edge = [(11, Role::Group), (id, role.clone()), WINDOW];
            assert_eq!(gets(&edge, &button), ("other", id), "{role:?}");
            assert_eq!(gets(&edge[1..], &button), ("other", id), "{role:?}");
            // A page has its dialogs in it, as well as all the rest.
            let page = (2, Role::WebArea);
            let link = [(3, Role::Link), page.clone()];
            let edge_there = [(11, Role::Group), (id, role.clone()), page];
            assert_eq!(gets(&edge_there, &link), ("other", id), "{role:?}");
            // Nothing is over what is in it.
            let inside = [(15, Role::Button), (id, role), WINDOW];
            assert_eq!(gets(&edge, &inside), ("target", 0));
            // And without a window of the target there is nothing to compare.
            assert_eq!(gets(&edge, &button[..2]), ("target", 0));
        }
        // Two windows of a file manager, one over the other.
        let file = |cell, row, window| {
            [
                (cell + 100, Role::StaticText),
                (cell, Role::Cell),
                (row, Role::Row),
                (window, Role::Window),
            ]
        };
        assert_eq!(gets(&file(20, 21, 2), &file(30, 31, 3)), ("other", 20));
        assert_eq!(gets(&file(20, 21, 2), &file(20, 21, 2)), ("target", 0));
        // Another column of the same row is not.
        assert_eq!(gets(&file(22, 21, 2), &file(20, 21, 2)), ("target", 0));
    }

    #[test]
    fn what_the_target_is_a_part_of_is_not_over_it() {
        let link = [
            (5, Role::Link),
            (6, Role::Cell),
            (7, Role::Row),
            (4, Role::Table),
            WINDOW,
        ];
        assert_eq!(gets(&link[1..], &link), ("target", 0));
        assert_eq!(gets(&link[2..], &link), ("target", 0));
        // A page of a GTK 3 window is in its tab.
        let tab = [(3, Role::Tab), (2, Role::TabGroup), WINDOW];
        let text = [&[(6, Role::StaticText)], &tab[..]].concat();
        let button = [&[(5, Role::Button)], &tab[..]].concat();
        assert_eq!(gets(&text, &text), ("target", 0));
        assert_eq!(gets(&text, &button), ("target", 0));
        assert_eq!(gets(&button, &text), ("other", 5));
        // What has no identity is nothing that is known.
        let nameless = [(0, Role::Button)];
        assert_eq!(gets(&nameless, &nameless), ("other", 0));
        assert_eq!(gets(&[], &button), ("target", 0));
        assert_eq!(gets(&button, &[]), ("target", 0));
    }

    #[test]
    fn a_menu_is_over_what_it_hangs_from() {
        let file = [(5, Role::Cell), (6, Role::List), WINDOW];
        let trash = |then: &[(u64, Role)]| {
            let item = [
                (8, Role::StaticText),
                (7, Role::MenuItem),
                (9, other("menu")),
            ];
            [&item[..], then].concat()
        };
        let menu = trash(&file);
        assert_eq!(gets(&menu, &file), ("other", 7));
        assert_eq!(gets(&menu, &file[1..]), ("other", 7));
        assert_eq!(gets(&menu[2..], &file), ("other", 9));
        assert_eq!(gets(&menu, &menu[1..]), ("target", 0));
        // The button that opened it: what is in it is no part of that, by
        // whose name it would be judged.
        let button = [(5, Role::MenuButton), WINDOW];
        let popover = [
            &[(8, Role::Image), (7, Role::Group), (9, other("popover"))],
            &button[..],
        ]
        .concat();
        for from in 0..3 {
            assert_eq!(gets(&popover, &popover[from..]), ("target", 0), "{from}");
            assert_eq!(gets(&popover[from..], &popover), ("target", 0), "{from}");
        }
        assert_eq!(gets(&popover, &button), ("other", 9));
        // It is closed: what is there now is not in it.
        let item = trash(&button);
        assert_eq!(gets(&button, &item), ("other", 5));
        let text = [(11, Role::StaticText), (12, Role::Group), WINDOW];
        assert_eq!(gets(&text, &item), ("other", 11));
        // An app that tells its window and no more says nothing of a menu.
        assert_eq!(gets(&[WINDOW], &item[1..]), ("target", 0));
        assert_eq!(gets(&[WINDOW], &item), ("control", 7));
    }

    #[test]
    fn a_tooltip_goes_by_itself() {
        let tip = [(5, Role::StaticText), (6, other("tooltip"))];
        assert!(in_tooltip(&all(&tip)));
        assert!(in_tooltip(&all(&[(6, other("helptag"))])));
        assert!(!in_tooltip(&all(&[(5, Role::StaticText), WINDOW])));
    }
}
