//! What is offered below a field while somebody fills it in.
//!
//! A browser remembers what was entered in such a field before, and shows it
//! in a window of its own as soon as the field has the focus:
//!
//! ```text
//! window "Book a table - Browser"
//!   text_field "Surname" ="Da" focused
//! window ""
//!   list "Autofill"
//!     row "Dahl"
//! ```
//!
//! It goes when the focus does. So it is no reason to look at the page again:
//! nothing in there has changed, and the next field can be filled in.

use crate::menus::InTree;
use crate::snapshot::Role;
use crate::under::is_layer;

/// Which of `elements` are in a window that only offers something for a
/// field: it has no name, and nothing in it but a list and its entries. The
/// window itself is one of them, too.
pub fn in_offers(elements: &[impl InTree]) -> Vec<bool> {
    // The window, the dialog or the menu that each is in, or is.
    let mut layers: Vec<Option<usize>> = Vec::with_capacity(elements.len());
    // Is there a list in it? `None` if it holds something else, too.
    let mut lists: Vec<Option<bool>> = vec![None; elements.len()];
    for (i, e) in elements.iter().enumerate() {
        if is_layer(e.role()) {
            let nameless = *e.role() == Role::Window && e.label().trim().is_empty();
            lists[i] = nameless.then_some(false);
            layers.push(Some(i));
            continue;
        }
        // A parent comes before its children.
        let up = e.parent().map(|up| up as usize).filter(|up| *up < i);
        let layer = up.and_then(|up| layers[up]);
        layers.push(layer);
        let Some(layer) = layer else { continue };
        match e.role() {
            Role::List => lists[layer] = lists[layer].map(|_| true),
            Role::Row | Role::Cell | Role::StaticText | Role::Image => {}
            Role::Group | Role::ScrollArea => {}
            Role::Other(name) if name == "separator" => {}
            _ => lists[layer] = None,
        }
    }
    let offers = |layer: &Option<usize>| layer.is_some_and(|l| lists[l] == Some(true));
    layers.iter().map(offers).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Part(Role, &'static str, Option<u32>);

    impl InTree for Part {
        fn role(&self) -> &Role {
            &self.0
        }
        fn label(&self) -> &str {
            self.1
        }
        fn parent(&self) -> Option<u32> {
            self.2
        }
    }

    /// As Chrome tells it on Linux.
    fn a_field_with_offers() -> Vec<Part> {
        vec![
            Part(Role::Window, "Book a table - Browser", None),
            Part(Role::TextField, "Surname", Some(0)),
            Part(Role::Window, "", None),
            Part(Role::List, "Autofill", Some(2)),
            Part(Role::Group, "", Some(3)),
            Part(Role::Row, "Dahl", Some(4)),
            Part(Role::Other("separator".into()), "", Some(4)),
            Part(Role::Row, "Manage addresses", Some(4)),
        ]
    }

    #[test]
    fn a_nameless_window_with_a_list_alone_is_an_offer() {
        let all = a_field_with_offers();
        let is: Vec<bool> = (0..all.len()).map(|i| i > 1).collect();
        assert_eq!(in_offers(&all), is);
    }

    type Change = fn(&mut Vec<Part>);

    #[test]
    fn a_window_with_anything_else_is_none() {
        let changes: [(&str, Change); 6] = [
            ("it has a name", |all| all[2].1 = "Save address?"),
            ("it is a dialog", |all| all[2].0 = Role::Dialog),
            ("there is a button", |all| {
                all.push(Part(Role::Button, "Save", Some(4)));
            }),
            ("there is a field", |all| {
                all.push(Part(Role::TextField, "Search", Some(2)));
            }),
            ("there are commands", |all| all[5].0 = Role::MenuItem),
            ("there is no list", |all| all[3].0 = Role::Group),
        ];
        for (what, change) in changes {
            let mut all = a_field_with_offers();
            change(&mut all);
            assert!(!in_offers(&all).contains(&true), "{what}");
        }
        // A list in the page is a part of the page.
        let mut all = a_field_with_offers();
        all[3].2 = Some(0);
        assert!(!in_offers(&all).contains(&true));
    }
}
