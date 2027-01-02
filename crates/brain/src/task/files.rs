//! Files on a Mac, where the next step is plain and small models miss it.
//!
//! - TextEdit begins with rich text. What is saved there as "ideas.txt" is
//!   called "ideas.txt.rtf" in the end, and the model said that it was done.
//! - Asked to compress one folder, a model pressed "Compress" while another
//!   file was chosen, and that one was compressed.
//! - It pressed "Rename", and then Escape, with the field for the new name open.
//! - To move a file, the Finder has "Copy" in the one folder and "Move Item
//!   Here" in the other one. The model looked for a way in the first.
//!
//! So Deskmage does these steps by itself, each once. If one of them leads
//! nowhere, the rest is left to the model.

use deskmage_core::action::{Action, MouseButton, Target};
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role, Snapshot};

use super::{PLACES, has_pressed, is_place};
use crate::planner::Did;
use crate::planner::compact::upward;

const FINDER: &str = "com.apple.finder";
const TEXT_EDIT: &str = "com.apple.TextEdit";
/// The command that makes rich text plain, and the other way round.
const MAKE_PLAIN: &str = "cmd+shift+t";
const MOVE_HERE: &str = "Move Item Here";

/// The step that is plain from `request`, what was done, and the screen.
pub(super) fn step(request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<Action> {
    let screen = screen?;
    let (_, app) = screen.apps.first()?;
    let step = match app.bundle_id.as_deref()? {
        b if b.eq_ignore_ascii_case(FINDER) => {
            let shows = app.window_title.as_deref().unwrap_or_default();
            in_the_finder(&order(request)?, did, screen, shows)
        }
        b if b.eq_ignore_ascii_case(TEXT_EDIT) => {
            let title = app.window_title.as_deref().unwrap_or_default();
            (wants_plain_text(request) && !title.contains('.') && is_new_and_rich(screen))
                .then(|| key(MAKE_PLAIN))?
        }
        _ => None,
    }?;
    let tried = did.iter().any(|d| match d {
        Did::Step { action, .. } => is_the_same(action, &step),
        _ => false,
    });
    (!tried).then_some(step)
}

fn is_the_same(a: &Action, b: &Action) -> bool {
    let named = |t: &Target| t.label.as_deref().map(label_key);
    match (a, b) {
        (Action::Press { target: a }, Action::Press { target: b })
        | (Action::SetValue { target: a, .. }, Action::SetValue { target: b, .. }) => {
            named(a) == named(b)
        }
        (
            Action::Click {
                target: a,
                button: with,
                ..
            },
            Action::Click {
                target: b,
                button: and,
                ..
            },
        ) => with == and && named(a) == named(b),
        (Action::Key { combo: a, .. }, Action::Key { combo: b, .. }) => a == b,
        _ => false,
    }
}

/// What a request wants done to one file or folder, if that is all it wants.
#[derive(Debug, PartialEq)]
enum Order {
    Compress(Called),
    Rename(Called, String),
    Move(Called, &'static str),
}

/// What a request calls a file: "Photos folder" may be a folder that is called
/// just that, or "Photos".
#[derive(Debug, PartialEq)]
struct Called(Vec<String>);

impl Called {
    fn read(text: &str) -> Option<Called> {
        const KINDS: [&str; 5] = ["folder", "file", "document", "picture", "image"];
        let text = without_place(without_article(text));
        let mut names = vec![unquoted(text).to_string()];
        let (first, rest) = text.split_once(' ').unwrap_or((text, ""));
        if KINDS.iter().any(|k| first.eq_ignore_ascii_case(k)) {
            let named = ["called ", "named "];
            let named = named.iter().find_map(|n| cut_prefix(rest, n));
            names.push(unquoted(named.unwrap_or(rest)).to_string());
        }
        let (rest, last) = text.rsplit_once(' ').unwrap_or(("", text));
        if KINDS.iter().any(|k| last.eq_ignore_ascii_case(k)) {
            names.push(unquoted(rest).to_string());
        }
        names.retain(|n| !n.is_empty());
        (!names.is_empty()).then_some(Called(names))
    }

    /// Whether `name` is that, and if not, whether it is but for its ending.
    fn is(&self, name: &str) -> (bool, bool) {
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        let but = ending(name).map(|e| &name[..name.len() - e.len()]);
        let any = |name: &str| self.0.iter().any(|n| same(n, name));
        (any(name), but.is_some_and(any))
    }
}

/// ".txt" of "plan.txt".
fn ending(name: &str) -> Option<&str> {
    let at = name.rfind('.').filter(|&at| at > 0)?;
    let it = &name[at + 1..];
    let is_one = (1..=5).contains(&it.len()) && it.chars().all(|c| c.is_ascii_alphanumeric());
    is_one.then(|| &name[at..])
}

fn cut_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| s[prefix.len()..].trim_start())
}

fn without_article(s: &str) -> &str {
    let s = s.trim();
    let all = ["the ", "my ", "our "];
    all.iter().find_map(|a| cut_prefix(s, a)).unwrap_or(s)
}

fn unquoted(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, '"' | '“' | '”' | '‘' | '’' | '\''))
}

/// One of [`PLACES`]: "my Documents folder", "the desktop".
fn place(s: &str) -> Option<&'static str> {
    let s = without_article(s);
    let bare = s.len().checked_sub(" folder".len());
    let bare = bare.filter(|&at| {
        s.get(at..)
            .is_some_and(|end| end.eq_ignore_ascii_case(" folder"))
    });
    let name = unquoted(bare.map_or(s, |at| &s[..at]));
    PLACES
        .iter()
        .find(|p| p.eq_ignore_ascii_case(name))
        .copied()
}

/// "Photos in Documents" is "Photos".
fn without_place(s: &str) -> &str {
    let ways = [" in ", " from ", " on ", " inside "];
    let cut = ways.iter().filter_map(|w| {
        let at = s.to_ascii_lowercase().rfind(w)?;
        place(&s[at + w.len()..]).map(|_| at)
    });
    cut.min().map_or(s, |at| s[..at].trim())
}

fn order(request: &str) -> Option<Order> {
    let mut all = request.trim().trim_end_matches(['.', '!', '?', ' ']);
    for asks in ["please ", "can you ", "could you ", "would you ", "please "] {
        all = cut_prefix(all, asks).unwrap_or(all);
    }
    let end = all.len().checked_sub(" please".len());
    let end = end.filter(|&at| {
        all.get(at..)
            .is_some_and(|e| e.eq_ignore_ascii_case(" please"))
    });
    all = end.map_or(all, |at| all[..at].trim_end_matches([',', ' ']));
    let (verb, rest) = all.split_once(' ')?;
    // Lower case, where each letter keeps its place.
    let low = rest.to_ascii_lowercase();
    let split = |words: &[&str]| {
        let at = words.iter().filter_map(|w| Some((low.rfind(w)?, w.len())));
        let (at, len) = at.max()?;
        Some((&rest[..at], &rest[at + len..]))
    };
    match verb.to_ascii_lowercase().as_str() {
        "compress" | "zip" => Some(Order::Compress(Called::read(rest)?)),
        "rename" => {
            let (what, to) = split(&[" to ", " as ", " into "])?;
            let to = without_place(to.trim());
            let name = unquoted(to);
            // "to Holiday and open it" says more than a name.
            let more = [" and ", " then ", ", ", "/", ":"];
            let is_plain = name.len() < to.len() || !more.iter().any(|m| to.contains(m));
            (is_plain && !name.is_empty())
                .then_some(Order::Rename(Called::read(what)?, name.to_string()))
        }
        "move" => {
            let (what, to) = split(&[" to ", " into ", " onto "])?;
            Some(Order::Move(Called::read(what)?, place(to)?))
        }
        _ => None,
    }
}

/// The one file that is called so in the list of the window in front.
fn listed<'a>(screen: &'a Snapshot, called: &Called) -> Option<&'a Element> {
    let all = &screen.elements;
    // "list view", "icon view"; the list beside it is the "sidebar".
    let is_view = |e: &Element| {
        e.role == Role::List && e.label.trim().to_ascii_lowercase().ends_with(" view")
    };
    let here = |role: Role| {
        let of_it = (0..all.len()).filter(move |&i| all[i].role == role);
        of_it.filter(|&i| upward(all, i).any(|a| is_view(&all[a])))
    };
    let only = |role: Role, but: bool| {
        let is = |i: &usize| match called.is(&all[*i].label) {
            (it, _) if !but => it,
            (_, it) => it,
        };
        let mut found = here(role).filter(is);
        found.next().filter(|_| found.next().is_none())
    };
    let found = [Role::Row, Role::Image]
        .into_iter()
        .find_map(|role| only(role.clone(), false).or_else(|| only(role, true)))?;
    Some(&all[found])
}

fn on(e: &Element) -> Target {
    Target {
        element: Some(e.token),
        ..Target::label(&e.label)
    }
}

fn key(combo: &str) -> Option<Action> {
    Some(Action::Key {
        combo: combo.parse().ok()?,
        target: None,
    })
}

/// A command of the menu bar that can be used now.
fn command(screen: &Snapshot, name: &str) -> Option<Action> {
    let is = |e: &&Element| e.role == Role::MenuItem && e.enabled && e.label.trim() == name;
    let it = screen.elements.iter().find(is)?;
    Some(Action::Press { target: on(it) })
}

/// What chooses a file, as its menu goes with it.
fn choose(e: &Element) -> Action {
    Action::Click {
        target: on(e),
        button: MouseButton::Right,
        count: 1,
        modifiers: Vec::new(),
    }
}

/// The next step for `order`, in a window that shows the folder `shows`.
fn in_the_finder(order: &Order, did: &[Did], screen: &Snapshot, shows: &str) -> Option<Action> {
    match order {
        Order::Compress(what) => {
            let it = listed(screen, what)?;
            command(screen, &format!("Compress “{}”", it.label.trim())).or_else(|| Some(choose(it)))
        }
        Order::Rename(what, to) => {
            if !has_pressed(did, |l| label_key(l).starts_with("rename")) {
                return None;
            }
            let mut all = screen.elements.iter();
            let field = all.find(|e| e.role == Role::TextField && e.focused && e.enabled)?;
            let now = field.value.as_deref()?;
            // "plan" for "draft.txt" stays a text.
            let kept = ending(now).filter(|_| ending(to).is_none());
            let to = format!("{to}{}", kept.unwrap_or_default());
            if now == to {
                return key("Return");
            }
            let (is, but) = what.is(now);
            (is || but).then(|| Action::SetValue {
                target: on(field),
                value: to,
            })
        }
        Order::Move(what, to) => {
            let name = |l: &str| {
                let it = l.trim().strip_prefix("Copy “")?.strip_suffix('”')?;
                let (is, but) = what.is(it);
                (is || but).then_some(())
            };
            let is_copied = has_pressed(did, |l| name(l).is_some());
            if is_place(shows, to) {
                return command(screen, MOVE_HERE).filter(|_| is_copied);
            }
            if is_copied {
                let mut all = screen.elements.iter();
                let way =
                    all.find(|e| e.role == Role::Row && e.enabled && is_place(&e.label, to))?;
                return Some(Action::Press { target: on(way) });
            }
            let it = listed(screen, what)?;
            command(screen, &format!("Copy “{}”", it.label.trim())).or_else(|| Some(choose(it)))
        }
    }
}

/// Whether a request wants a text without looks: it names a file such as
/// "ideas.txt", or a text file.
fn wants_plain_text(request: &str) -> bool {
    let low = request.to_lowercase();
    let ends = |w: &str| {
        let w = w.trim_matches(|c: char| !c.is_alphanumeric());
        [".txt", ".md", ".csv", ".log"]
            .iter()
            .any(|e| w.ends_with(e))
    };
    let says = low.contains("text file") || low.contains("plain text");
    let rich = low.contains(".rtf") || low.contains("rich text");
    !rich && (says || low.split_whitespace().any(ends))
}

/// Whether TextEdit shows a new document with nothing in it, and the bar for
/// how a text looks, which plain text does not have.
fn is_new_and_rich(screen: &Snapshot) -> bool {
    let all = &screen.elements;
    let has = |role: Role| all.iter().any(|e| e.role == role);
    let mut texts = all.iter().filter(|e| e.role == Role::TextArea);
    let is_empty = texts
        .next()
        .is_some_and(|t| t.value.as_deref().unwrap_or_default().is_empty());
    is_empty && texts.next().is_none() && has(Role::CheckBox) && !has(Role::Dialog)
}

#[cfg(test)]
mod tests {
    use deskmage_core::geometry::Rect;
    use deskmage_core::snapshot::{AppContext, ElementSource};
    use deskmage_core::token::ElementToken;

    use super::*;

    fn screen(app: &str, title: &str, all: &[(Role, &str, Option<u32>)]) -> Snapshot {
        let element = |(i, (role, label, parent)): (u32, &(Role, &str, Option<u32>))| Element {
            token: ElementToken::new(7, i),
            source: ElementSource::Ax,
            identity: i.into(),
            role: role.clone(),
            label: (*label).into(),
            value: None,
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent: *parent,
        };
        Snapshot {
            generation: 7,
            apps: vec![(
                ElementSource::Ax,
                AppContext {
                    bundle_id: Some(app.into()),
                    window_title: Some(title.into()),
                    ..AppContext::default()
                },
            )],
            elements: (0u32..).zip(all).map(element).collect(),
        }
    }

    /// The Finder with these files, and these commands in its menus.
    fn finder(shows: &str, files: &[&str], commands: &[&str]) -> Snapshot {
        let mut all = vec![
            (Role::List, "sidebar", None),
            (Role::Row, "Documents", Some(0)),
            (Role::Row, "Downloads", Some(0)),
            (Role::List, "list view", None),
        ];
        all.extend(files.iter().map(|f| (Role::Row, *f, Some(3))));
        all.extend(commands.iter().map(|c| (Role::MenuItem, *c, None)));
        screen(FINDER, shows, &all)
    }

    fn done(action: Action) -> Did {
        Did::Step {
            action: Box::new(action),
            failed: None,
            idle: false,
        }
    }

    /// What is done, in a few words, until nothing is plain any more.
    fn told(a: &Action) -> String {
        let name = |t: &Target| t.label.clone().unwrap_or_default();
        match a {
            Action::Press { target } => format!("press {}", name(target)),
            Action::Click { target, .. } => format!("menu {}", name(target)),
            Action::SetValue { value, .. } => format!("set {value}"),
            Action::Key { combo, .. } => format!("key {combo}"),
            a => a.op_name().into(),
        }
    }

    #[test]
    fn an_order_for_one_file_is_understood() {
        let called = |names: &[&str]| Called(names.iter().map(|n| n.to_string()).collect());
        for (request, want) in [
            (
                "compress the folder Photos in Documents",
                Some(Order::Compress(called(&["folder Photos", "Photos"]))),
            ),
            (
                "Please zip my Photos folder.",
                Some(Order::Compress(called(&["Photos folder", "Photos"]))),
            ),
            (
                "rename the folder Summer in Documents to Holiday",
                Some(Order::Rename(
                    called(&["folder Summer", "Summer"]),
                    "Holiday".into(),
                )),
            ),
            (
                "Rename draft.txt to “plan and budget.txt” in my Documents folder, please",
                Some(Order::Rename(
                    called(&["draft.txt"]),
                    "plan and budget.txt".into(),
                )),
            ),
            (
                "move invoice.pdf from Downloads to Documents",
                Some(Order::Move(called(&["invoice.pdf"]), "Documents")),
            ),
            (
                "can you move the file called \"to do.txt\" to the desktop?",
                Some(Order::Move(
                    called(&["file called \"to do.txt", "to do.txt"]),
                    "Desktop",
                )),
            ),
            // More than that, or something else.
            ("rename Summer to Holiday and open it", None),
            ("move invoice.pdf to the archive", None),
            ("move to Documents", None),
            ("compress", None),
            ("write a note about moving to Downloads", None),
            ("rename Übung zu Prüfung", None),
        ] {
            assert_eq!(order(request), want, "{request}");
        }
    }

    #[test]
    fn what_is_compressed_is_what_was_named() {
        const PHOTOS: &str = "compress the folder Photos in Documents";
        let files = ["budget copy.txt", "Photos", "Photos.zip"];
        let other = finder("Documents", &files, &["Compress “budget copy.txt”"]);
        let it = step(PHOTOS, &[], Some(&other)).expect("a step");
        assert_eq!(told(&it), "menu Photos");
        let chosen = finder("Documents", &files, &["Compress “Photos”"]);
        let then = step(PHOTOS, &[done(it.clone())], Some(&chosen)).expect("a step");
        assert_eq!(told(&then), "press Compress “Photos”");
        // Each once.
        let did = [done(it.clone()), done(then)];
        assert_eq!(step(PHOTOS, &did, Some(&other)), None);
        assert_eq!(step(PHOTOS, &did, Some(&chosen)), None);
        assert_eq!(step(PHOTOS, &[done(it)], Some(&other)), None);
        // It is not there, or there is more than one.
        let gone = finder("Downloads", &["budget.txt"], &[]);
        assert_eq!(step(PHOTOS, &[], Some(&gone)), None);
        let two = finder("Documents", &["Photos.zip", "Photos.txt"], &[]);
        assert_eq!(step(PHOTOS, &[], Some(&two)), None);
        // A folder beside the files is none of them.
        let beside = finder("Documents", &["a.txt"], &[]);
        assert_eq!(step("compress Downloads", &[], Some(&beside)), None);
        // Another app has other ways.
        let mut else_where = other.clone();
        else_where.apps[0].1.bundle_id = Some("org.gnome.Nautilus".into());
        assert_eq!(step(PHOTOS, &[], Some(&else_where)), None);
    }

    #[test]
    fn a_new_name_goes_into_the_field_for_it() {
        let open = |value: &str| {
            let mut s = finder("Documents", &["budget.txt"], &["Rename"]);
            s.elements[0].role = Role::TextField;
            s.elements[0].value = Some(value.into());
            s.elements[0].focused = true;
            s
        };
        let pressed = [done(Action::Press {
            target: Target::label("Rename"),
        })];
        let says = |request: &str, did: &[Did], value: &str| {
            step(request, did, Some(&open(value))).map(|a| told(&a))
        };
        let summer = "rename the folder Summer in Documents to Holiday";
        assert_eq!(
            says(summer, &pressed, "Summer").as_deref(),
            Some("set Holiday")
        );
        assert_eq!(
            says(summer, &pressed, "Holiday").as_deref(),
            Some("key Return")
        );
        // The ending stays.
        assert_eq!(
            says("rename draft to plan", &pressed, "draft.txt").as_deref(),
            Some("set plan.txt")
        );
        assert_eq!(
            says("rename draft.txt to plan.md", &pressed, "draft.txt").as_deref(),
            Some("set plan.md")
        );
        // The field is for something else.
        assert_eq!(says(summer, &pressed, "budget.txt"), None);
        assert_eq!(says(summer, &[], "Summer"), None);
    }

    #[test]
    fn a_file_is_moved_with_copy_and_move() {
        const MOVE: &str = "move invoice.pdf from Downloads to Documents";
        let mut did = Vec::new();
        let mut next = |s: &Snapshot| {
            let it = step(MOVE, &did, Some(s))?;
            let told = told(&it);
            did.push(done(it));
            Some(told)
        };
        let not_yet = finder("runner", &["Downloads", "Documents"], &[]);
        let files = ["boarding-pass.pdf", "invoice.pdf"];
        let here = finder("Downloads", &files, &["Copy “Downloads” as Pathname"]);
        let chosen = finder("Downloads", &files, &["Copy “invoice.pdf”"]);
        let there = finder("Documents", &["budget.txt"], &[MOVE_HERE]);
        let moved = finder("Documents", &["budget.txt", "invoice.pdf"], &[MOVE_HERE]);
        // The way to the first folder is the model's.
        assert_eq!(next(&not_yet), None);
        assert_eq!(next(&here).as_deref(), Some("menu invoice.pdf"));
        assert_eq!(next(&chosen).as_deref(), Some("press Copy “invoice.pdf”"));
        assert_eq!(next(&chosen).as_deref(), Some("press Documents"));
        assert_eq!(next(&there).as_deref(), Some("press Move Item Here"));
        assert_eq!(next(&moved), None);
        // Nothing was copied: what would be moved here?
        assert_eq!(step(MOVE, &[], Some(&there)), None);
    }

    #[test]
    fn a_text_file_is_made_of_plain_text() {
        const IDEAS: &str = "create a text file called ideas.txt in Documents that says Hello";
        let bar = [
            (Role::TextArea, "", None),
            (Role::CheckBox, "bold", None),
            (Role::CheckBox, "italic", None),
        ];
        let new = screen(TEXT_EDIT, "Untitled", &bar);
        let it = step(IDEAS, &[], Some(&new)).expect("a step");
        assert_eq!(it, key(MAKE_PLAIN).expect("a key"));
        // Once: pressed again, it would make rich text of it.
        assert_eq!(step(IDEAS, &[done(it)], Some(&new)), None);
        for (request, want) in [
            ("save a note as todo.md", true),
            ("write Buy milk and eggs", false),
            ("make a rich text file with my name", false),
            ("save it as letter.rtf, not letter.txt", false),
        ] {
            let it = step(request, &[], Some(&new));
            assert_eq!(it.is_some(), want, "{request}");
        }
        let plain = screen(TEXT_EDIT, "Untitled", &bar[..1]);
        assert_eq!(step(IDEAS, &[], Some(&plain)), None);
        let named = screen(TEXT_EDIT, "letter.rtf", &bar);
        assert_eq!(step(IDEAS, &[], Some(&named)), None);
        // With something in it, TextEdit would ask.
        let mut written = new.clone();
        written.elements[0].value = Some("Hello".into());
        assert_eq!(step(IDEAS, &[], Some(&written)), None);
    }
}
