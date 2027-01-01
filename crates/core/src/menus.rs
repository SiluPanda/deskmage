//! Commands in closed menus.
//!
//! On macOS much of what an app can do is only in the menus at the top of
//! the screen: often hundreds of commands, in menus that are closed, so no
//! window shows them. All of them would drown a planner. An observation
//! lists the ones that share a word with the request ([`MenuLook::About`]),
//! and a step may name any other one ([`MenuLook::Named`]).
//!
//! In a snapshot they come last, under a `menu_bar` that is in no window:
//!
//! ```text
//! menu_bar ""
//!   menu "File"
//!     menu_item "Export as PDF…"
//!   menu "View"
//!     menu_item "Show Sidebar" ="1"
//! ```
//!
//! Such a command has no place on the screen. It is pressed as it is, and
//! its menu stays closed ([`in_closed_menu`]).

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::firewall::normalize::label_key;
use crate::geometry::Rect;
use crate::snapshot::{Element, NativeHandle, RawElement, Role};

/// Most commands that are listed for a request.
const MOST: usize = 16;

/// Which commands of the closed menus an observation lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuLook {
    /// Those that share a word with this request.
    About(Arc<str>),
    /// Those of this name.
    Named(Arc<str>),
}

/// The closed menus of an app, as they are read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MenuBar {
    pub handle: u64,
    pub identity: u64,
    pub menus: Vec<Menu>,
    /// The commands of all menus, from the first menu's first on.
    pub commands: Vec<Command>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Menu {
    pub handle: u64,
    pub identity: u64,
    pub title: String,
    /// It opens from another menu ("Export To").
    #[serde(default)]
    pub inner: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub handle: u64,
    pub identity: u64,
    pub label: String,
    pub enabled: bool,
    /// It has a mark before it: the setting is on.
    #[serde(default)]
    pub marked: bool,
    /// The menu it is in, by its place in [`MenuBar::menus`].
    pub menu: usize,
}

impl MenuBar {
    /// Put the commands `look` asks for at the end of `elements`, each
    /// under its menu.
    fn list(&self, look: &MenuLook, elements: &mut Vec<RawElement>) {
        let picked = self.pick(look);
        if picked.is_empty() {
            return;
        }
        let entry = |handle, identity, role, label: &str, parent| RawElement {
            handle: NativeHandle(handle),
            identity,
            role,
            label: label.into(),
            value: None,
            frame: Rect::default(),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent,
        };
        let next = |e: &Vec<RawElement>| u32::try_from(e.len()).ok();
        let bar = next(elements);
        elements.push(entry(self.handle, self.identity, menu_bar(), "", None));
        let mut last: Option<(usize, Option<u32>)> = None;
        for c in picked {
            let Some(m) = self.menus.get(c.menu) else {
                continue;
            };
            let under = match last {
                Some((menu, at)) if menu == c.menu => at,
                _ => {
                    let at = next(elements);
                    let role = Role::Other("menu".into());
                    elements.push(entry(m.handle, m.identity, role, &m.title, bar));
                    last = Some((c.menu, at));
                    at
                }
            };
            elements.push(RawElement {
                value: c.marked.then(|| "1".into()),
                enabled: c.enabled,
                ..entry(c.handle, c.identity, Role::MenuItem, &c.label, under)
            });
        }
    }

    /// The commands `look` asks for, in the order of the menus.
    fn pick(&self, look: &MenuLook) -> Vec<&Command> {
        match look {
            MenuLook::Named(name) => {
                let want = label_key(name);
                let named = |c: &&Command| !want.is_empty() && label_key(&c.label) == want;
                self.commands.iter().filter(named).collect()
            }
            MenuLook::About(request) => {
                let request: BTreeSet<String> = words(request).into_iter().collect();
                let mut fit: Vec<(usize, usize)> = Vec::new();
                for (i, c) in self.commands.iter().enumerate() {
                    let mut own = words(&c.label);
                    // In "Export To", "PDF" says little.
                    if let Some(m) = self.menus.get(c.menu).filter(|m| m.inner) {
                        own.extend(words(&m.title));
                    }
                    let shared = request.iter().filter(|r| own.iter().any(|o| alike(r, o)));
                    match shared.count() {
                        0 => {}
                        n => fit.push((n, i)),
                    }
                }
                fit.sort_by_key(|(n, i)| (Reverse(*n), *i));
                fit.truncate(MOST);
                fit.sort_by_key(|(_, i)| *i);
                fit.into_iter().map(|(_, i)| &self.commands[i]).collect()
            }
        }
    }
}

/// Words that say nothing about which command is meant.
const FEW: [&str; 32] = [
    "the", "and", "for", "with", "from", "into", "this", "that", "you", "can", "could", "please",
    "all", "new", "app", "file", "window", "view", "edit", "help", "it", "a", "an", "to", "in",
    "of", "my", "me", "on", "at", "is", "as",
];

/// The words of `s` that say something, in lower case.
fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().nth(1).is_some() && !FEW.contains(w))
        .map(str::to_string)
        .collect()
}

/// Do two words mean the same? They are equal, or one is the other with a
/// few letters more ("export", "exported"), or they begin alike ("duplicate",
/// "duplication").
fn alike(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (na, nb) = (a.chars().count(), b.chars().count());
    let (short, long, more) = match na <= nb {
        true => (a, b, nb - na),
        false => (b, a, na - nb),
    };
    if na.min(nb) >= 3 && more <= 3 && long.starts_with(short) {
        return true;
    }
    na.min(nb) >= 5 && a.chars().take(5).eq(b.chars().take(5))
}

/// The role of what holds the closed menus.
fn menu_bar() -> Role {
    Role::Other("menu_bar".into())
}

/// What the rules here need to know of an element, read or installed.
pub trait InTree {
    fn role(&self) -> &Role;
    fn label(&self) -> &str;
    fn parent(&self) -> Option<u32>;
}

impl InTree for RawElement {
    fn role(&self) -> &Role {
        &self.role
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn parent(&self) -> Option<u32> {
        self.parent
    }
}

impl InTree for Element {
    fn role(&self) -> &Role {
        &self.role
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn parent(&self) -> Option<u32> {
        self.parent
    }
}

/// Is the element at `index` one of a closed menu's: a command of the app
/// that no window shows? (A menu bar in a window, as on other systems, is
/// there to be seen, and so is a menu that is open.)
pub fn in_closed_menu(elements: &[impl InTree], index: usize) -> bool {
    let mut at = index;
    // A parent comes before its children.
    while let Some(up) = elements.get(at).and_then(InTree::parent) {
        if up as usize >= at {
            return false;
        }
        at = up as usize;
    }
    elements.get(at).is_some_and(|e| *e.role() == menu_bar())
}

/// Put the commands `look` asks for at the end of an app's `elements`. The
/// menus are only `read` if a command can be given now.
pub fn add_commands(
    look: &MenuLook,
    elements: &mut Vec<RawElement>,
    read: impl FnOnce() -> Option<MenuBar>,
) {
    if let Some(bar) = within_reach(elements).then(read).flatten() {
        bar.list(look, elements);
    }
}

/// Can a command of the closed menus be given now? Not while the window in
/// front (the first) is a dialog, has one, or has a menu open: then that is
/// what is to be answered first.
fn within_reach(elements: &[RawElement]) -> bool {
    let first = elements
        .iter()
        .skip(1)
        .position(|e| e.parent.is_none())
        .map_or(elements.len(), |i| i + 1);
    !elements[..first].iter().any(|e| match &e.role {
        Role::Dialog => true,
        Role::Other(o) => o == "menu",
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One menu of an example: its name and its items, each with whether it
    /// can be chosen, whether it is marked, and what opens from it.
    type Example = (String, Vec<(String, bool, bool, Vec<(String, bool, bool)>)>);

    fn bar(menus: &[Example]) -> MenuBar {
        let mut out = MenuBar {
            handle: 1,
            identity: 1,
            ..Default::default()
        };
        let mut id = 1;
        let mut next = || {
            id += 1;
            id
        };
        for (title, items) in menus {
            let outer = out.menus.len();
            out.menus.push(Menu {
                handle: next(),
                identity: id_of(title),
                title: title.clone(),
                inner: false,
            });
            for (label, enabled, marked, inside) in items {
                if inside.is_empty() {
                    out.commands.push(Command {
                        handle: next(),
                        identity: id_of(label),
                        label: label.clone(),
                        enabled: *enabled,
                        marked: *marked,
                        menu: outer,
                    });
                    continue;
                }
                let menu = out.menus.len();
                out.menus.push(Menu {
                    handle: next(),
                    identity: id_of(label),
                    title: label.clone(),
                    inner: true,
                });
                for (label, enabled, marked) in inside {
                    out.commands.push(Command {
                        handle: next(),
                        identity: id_of(label),
                        label: label.clone(),
                        enabled: *enabled,
                        marked: *marked,
                        menu,
                    });
                }
            }
        }
        out
    }

    fn id_of(name: &str) -> u64 {
        name.bytes()
            .fold(7, |h, b| h * 31 % 1_000_003 + u64::from(b))
    }

    fn plain(role: Role, label: &str, parent: Option<u32>) -> RawElement {
        RawElement {
            handle: NativeHandle(0),
            identity: 0,
            role,
            label: label.into(),
            value: None,
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent,
        }
    }

    /// What is listed, as the menus with their commands.
    fn shown(elements: &[RawElement]) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for e in elements {
            match &e.role {
                Role::Other(o) if o == "menu" => out.push((e.label.clone(), Vec::new())),
                Role::MenuItem => out.last_mut().unwrap().1.push(e.label.clone()),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn the_commands_told_are_those_the_small_model_was_trained_with() {
        #[derive(Deserialize)]
        struct Case {
            request: String,
            menus: Vec<Example>,
            shown: Vec<(String, Vec<String>)>,
        }
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../tests/data/menus.json")).unwrap();
        assert!(cases.len() > 20);
        for c in cases {
            let mut e = Vec::new();
            let look = MenuLook::About(c.request.as_str().into());
            bar(&c.menus).list(&look, &mut e);
            assert_eq!(shown(&e), c.shown, "{}", c.request);
        }
    }

    fn some_menus() -> MenuBar {
        let item = |s: &str, enabled, marked| (s.to_string(), enabled, marked, Vec::new());
        bar(&[
            (
                "File".into(),
                vec![
                    item("New Window", true, false),
                    (
                        "Export To".into(),
                        true,
                        false,
                        vec![("PDF…".into(), true, false), ("Word…".into(), false, false)],
                    ),
                    item("Export Again", false, false),
                ],
            ),
            ("View".into(), vec![item("Show Exports", true, true)]),
        ])
    }

    #[test]
    fn commands_come_last_under_their_menus() {
        let mut e = vec![
            plain(Role::Window, "Letter", None),
            plain(Role::Button, "Export", Some(0)),
        ];
        some_menus().list(&MenuLook::About("export the letter".into()), &mut e);
        let lines: Vec<String> = e[2..]
            .iter()
            .map(|e| {
                format!(
                    "{} {:?} {:?} {:?} {}",
                    e.role, e.label, e.parent, e.value, e.enabled
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                r#"menu_bar "" None None true"#,
                r#"menu "Export To" Some(2) None true"#,
                r#"menu_item "PDF…" Some(3) None true"#,
                r#"menu_item "Word…" Some(3) None false"#,
                r#"menu "File" Some(2) None true"#,
                r#"menu_item "Export Again" Some(6) None false"#,
                r#"menu "View" Some(2) None true"#,
                r#"menu_item "Show Exports" Some(8) Some("1") true"#,
            ]
        );
        assert!(e[2..].iter().all(|e| e.frame == Rect::default()));
        let closed: Vec<bool> = (0..e.len()).map(|i| in_closed_menu(&e, i)).collect();
        assert_eq!(closed[..2], [false; 2]);
        assert!(closed[2..].iter().all(|c| *c));
    }

    #[test]
    fn a_command_is_found_by_its_whole_name_and_nothing_is_added_without_one() {
        let named = |n: &str| {
            let mut e = Vec::new();
            some_menus().list(&MenuLook::Named(n.into()), &mut e);
            shown(&e)
        };
        assert_eq!(
            named("export again"),
            [("File".to_string(), vec!["Export Again".to_string()])]
        );
        // The dots only say that it asks for more.
        assert_eq!(
            named("PDF..."),
            [("Export To".to_string(), vec!["PDF…".to_string()])]
        );
        for part in ["Export", "Again", "", "…"] {
            assert_eq!(named(part), [], "{part:?}");
        }
        let mut e = Vec::new();
        some_menus().list(&MenuLook::About("what time is it".into()), &mut e);
        assert!(e.is_empty(), "no bar without a command");
    }

    #[test]
    fn menus_that_a_window_shows_are_not_closed_ones() {
        let menu = |s: &str| Role::Other(s.into());
        // As on Windows and Linux: the bar is in the window.
        let bar_in_window = [
            plain(Role::Window, "Notes", None),
            plain(menu("menu_bar"), "", Some(0)),
            plain(Role::MenuItem, "File", Some(1)),
        ];
        assert!(!(0..3).any(|i| in_closed_menu(&bar_in_window, i)));
        let context_menu = [
            plain(Role::Window, "Files", None),
            plain(Role::Row, "Trip", Some(0)),
            plain(menu("menu"), "", Some(1)),
            plain(Role::MenuItem, "Rename", Some(2)),
        ];
        assert!(!in_closed_menu(&context_menu, 3));
        assert!(!in_closed_menu(&context_menu, 9), "there is no such one");
    }

    #[test]
    fn a_dialog_or_an_open_menu_in_front_comes_before_the_menus() {
        let window = |parent| plain(Role::Window, "Letter", parent);
        assert!(within_reach(&[]), "an app without a window has menus too");
        assert!(within_reach(&[
            window(None),
            plain(Role::Button, "Send", Some(0))
        ]));
        assert!(!within_reach(&[
            window(None),
            plain(Role::Dialog, "Save", Some(0))
        ]));
        assert!(!within_reach(&[plain(Role::Dialog, "Open", None)]));
        let open = plain(Role::Other("menu".into()), "", Some(0));
        assert!(!within_reach(&[window(None), open]));
        // One behind the window in front has to wait.
        assert!(within_reach(&[
            window(None),
            plain(Role::Button, "Send", Some(0)),
            plain(Role::Dialog, "About", None),
        ]));

        let look = MenuLook::Named("PDF".into());
        let mut busy = vec![window(None), plain(Role::Dialog, "Save", Some(0))];
        add_commands(&look, &mut busy, || unreachable!("nobody can press one"));
        assert_eq!(busy.len(), 2);
        let mut free = vec![window(None)];
        add_commands(&look, &mut free, || Some(some_menus()));
        assert_eq!(shown(&free[1..]).len(), 1);
        add_commands(&look, &mut free, || None);
    }
}
