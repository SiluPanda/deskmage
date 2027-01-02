//! Files on a Mac, where the next step is plain and small models miss it.
//!
//! - TextEdit begins with rich text. What is saved there as "ideas.txt" is
//!   called "ideas.txt.rtf" in the end, and the model said that it was done.
//! - Asked to compress one folder, a model pressed "Compress" while another
//!   file was chosen, and that one was compressed.
//! - It pressed "Rename", and then Escape, with the field for the new name open.
//! - To move a file, the Finder has "Copy" in the one folder and "Move Item
//!   Here" in the other one. The model looked for a way in the first.
//! - It said that a file was moved that the folder in front did not have.
//! - Asked to move one to Pictures, which the list beside the files did not have,
//!   it took the folder "Pictures 2026", and said that it was in Pictures.
//!
//! So Deskmage does these steps by itself, each once, or twice where a slow
//! Mac may miss one. If that leads nowhere, the rest is left to the model. And
//! what the folder in front speaks against is not done ([`is_not_done`]).

use deskmage_core::action::{Action, MouseButton, Target};
use deskmage_core::firewall::normalize::label_key;
use deskmage_core::snapshot::{Element, Role, Snapshot};

use super::{PLACES, has_pressed, is_place, worked};
use crate::planner::Did;
use crate::planner::compact::upward;

const FINDER: &str = "com.apple.finder";
const TEXT_EDIT: &str = "com.apple.TextEdit";
/// The command that makes rich text plain, and the other way round.
const MAKE_PLAIN: &str = "cmd+shift+t";
const MOVE_HERE: &str = "Move Item Here";
/// The Finder's command for the folder that has all of [`PLACES`] in it.
const HOME: &str = "cmd+shift+h";

/// The step that is plain from `request`, what was done, and the screen.
pub(super) fn step(request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<Action> {
    let screen = screen?;
    let (_, app) = screen.apps.first()?;
    let step = match app.bundle_id.as_deref()? {
        b if b.eq_ignore_ascii_case(FINDER) => {
            let (first, then) = first_of(request);
            let order = order(first)?;
            // Where it goes from there is not plain any more.
            let is_moved = has_pressed(did, |l| l.trim() == MOVE_HERE);
            if then && is_moved && matches!(order, Order::Move(..)) {
                return None;
            }
            in_the_finder(&order, did, screen)
        }
        b if b.eq_ignore_ascii_case(TEXT_EDIT) => {
            let title = app.window_title.as_deref().unwrap_or_default();
            (wants_plain_text(request) && !title.contains('.') && is_new_and_rich(screen))
                .then(|| key(MAKE_PLAIN))?
        }
        _ => None,
    }?;
    let tried = did.iter().filter(|d| match d {
        Did::Step { action, .. } => is_the_same(action, &step),
        _ => false,
    });
    (tried.count() < times(&step, screen)).then_some(step)
}

/// How often a step is worth a try. A command is one that may do harm when it
/// comes twice. What only chooses a file, or shows a folder, does none.
fn times(step: &Action, screen: &Snapshot) -> usize {
    let is_row = |t: &Target| {
        let all = &screen.elements;
        all.iter()
            .any(|e| Some(e.token) == t.element && e.role == Role::Row)
    };
    match step {
        Action::Click { .. } | Action::SetValue { .. } => 2,
        // There, and then back again for the other folder.
        Action::Key { combo, .. } if combo.to_string() == HOME => 2,
        Action::Press { target } if is_row(target) => 2,
        _ => 1,
    }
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
struct Called {
    names: Vec<String>,
    /// The folder that it is in, if that is one of [`PLACES`].
    at: Option<&'static str>,
}

impl Called {
    fn only(name: String) -> Called {
        Called {
            names: vec![name],
            at: None,
        }
    }

    fn read(text: &str) -> Option<Called> {
        const KINDS: [&str; 5] = ["folder", "file", "document", "picture", "image"];
        let (text, at) = split_place(without_article(text));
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
        (!names.is_empty()).then_some(Called { names, at })
    }

    /// Whether `name` is that, and if not, whether it is but for its ending.
    fn is(&self, name: &str) -> (bool, bool) {
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        let but = ending(name).map(|e| &name[..name.len() - e.len()]);
        let any = |name: &str| self.names.iter().any(|n| same(n, name));
        (any(name), but.is_some_and(any))
    }

    fn is_or_so(&self, name: &str) -> bool {
        let (is, but) = self.is(name);
        is || but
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

/// "Photos in Documents" is "Photos", and where it is.
fn split_place(s: &str) -> (&str, Option<&'static str>) {
    let ways = [" in ", " from ", " on ", " inside "];
    let cut = ways.iter().filter_map(|w| {
        let at = s.to_ascii_lowercase().rfind(w)?;
        Some((at, place(&s[at + w.len()..])?))
    });
    let cut = cut.min_by_key(|(at, _)| *at);
    cut.map_or((s, None), |(at, place)| (s[..at].trim(), Some(place)))
}

/// The first thing that a request wants, and whether it wants more: "rename a.txt
/// to b.txt and open it". A name may have such words in it, too: "Read and Write".
fn first_of(request: &str) -> (&str, bool) {
    const THEN: [&str; 6] = [" and then ", ", then ", " then ", ", and ", " and ", ", "];
    const DO: [&str; 14] = [
        "open", "close", "move", "copy", "put", "rename", "compress", "zip", "delete", "print",
        "send", "show", "tell", "read",
    ];
    const IT: [&str; 9] = [
        "it", "them", "that", "this", "the", "my", "me", "its", "what",
    ];
    let low = request.to_ascii_lowercase();
    let goes_on = |at: usize| {
        let mut words = low[at..].split_whitespace();
        let is = |w: Option<&str>, of: &[&str]| {
            w.is_some_and(|w| of.contains(&w.trim_end_matches(['.', '!', '?', ','])))
        };
        is(words.next(), &DO) && is(words.next(), &IT)
    };
    let ends = THEN.iter().flat_map(|then| {
        let all = low.match_indices(then);
        all.filter(|(at, then)| goes_on(at + then.len()))
            .map(|(at, _)| at)
    });
    match ends.min() {
        Some(at) => (&request[..at], true),
        None => (request, false),
    }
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
            let (to, at) = split_place(to.trim());
            let name = unquoted(to);
            // "to Holiday and open it" says more than a name.
            let more = [" and ", " then ", ", ", "/", ":"];
            let is_plain = name.len() < to.len() || !more.iter().any(|m| to.contains(m));
            let mut what = Called::read(what)?;
            what.at = what.at.or(at);
            (is_plain && !name.is_empty()).then(|| Order::Rename(what, name.to_string()))
        }
        "move" => {
            let (what, to) = split(&[" to ", " into ", " onto "])?;
            Some(Order::Move(Called::read(what)?, place(to)?))
        }
        _ => None,
    }
}

/// The folder that the window in front shows.
fn shows(screen: &Snapshot) -> &str {
    let app = screen.apps.first();
    app.and_then(|(_, a)| a.window_title.as_deref())
        .unwrap_or_default()
}

/// The list of files in the Finder: "list view", "icon view". The list beside it
/// is the "sidebar".
fn is_view(e: &Element) -> bool {
    e.role == Role::List && e.label.trim().to_ascii_lowercase().ends_with(" view")
}

/// What is in that list.
fn in_view(screen: &Snapshot) -> impl Iterator<Item = &Element> {
    let all = &screen.elements;
    let here = move |i: &usize| upward(all, *i).any(|a| is_view(&all[a]));
    (0..all.len()).filter(here).map(move |i| &all[i])
}

/// The names of the files in it, also of one whose name can be changed now.
fn names(screen: &Snapshot) -> impl Iterator<Item = &str> {
    in_view(screen).filter_map(|e| match e.role {
        Role::Row | Role::Image => Some(&*e.label),
        Role::TextField => e.value.as_deref(),
        _ => None,
    })
}

/// The one file that is called so in the list of the window in front, unless
/// the request says that it is in another folder.
fn listed<'a>(screen: &'a Snapshot, called: &Called) -> Option<&'a Element> {
    if called.at.is_some_and(|at| !is_place(shows(screen), at)) {
        return None;
    }
    let only = |role: &Role, but: bool| {
        let is = |e: &&Element| match called.is(&e.label) {
            (it, _) if !but => it,
            (_, it) => it,
        };
        let mut found = in_view(screen).filter(|e| e.role == *role).filter(is);
        found.next().filter(|_| found.next().is_none())
    };
    [Role::Row, Role::Image]
        .iter()
        .find_map(|role| only(role, false).or_else(|| only(role, true)))
}

/// What shows this folder: its entry in the list beside the files. That may not
/// have it, as it is with Pictures on a new Mac. The home folder does.
fn way_to(screen: &Snapshot, place: &str) -> Option<Action> {
    let all = &screen.elements;
    let is_way = |e: &Element| e.role == Role::Row && e.enabled && is_place(&e.label, place);
    let among_files = |i: usize| upward(all, i).any(|a| is_view(&all[a]));
    let beside = (0..all.len()).find(|&i| is_way(&all[i]) && !among_files(i));
    if let Some(i) = beside {
        return Some(Action::Press {
            target: on(&all[i]),
        });
    }
    let has = |p: &&&str| names(screen).any(|n| n.trim().eq_ignore_ascii_case(p));
    if PLACES.iter().filter(has).count() < 3 {
        return key(HOME);
    }
    let mut files = in_view(screen).filter(|e| matches!(e.role, Role::Row | Role::Image));
    let it = files.find(|e| e.label.trim().eq_ignore_ascii_case(place))?;
    Some(Action::Click {
        target: on(it),
        button: MouseButton::Left,
        count: 2,
        modifiers: Vec::new(),
    })
}

/// What has no name is meant by where it is alone.
fn on(e: &Element) -> Target {
    match e.label.trim() {
        "" => Target::token(e.token),
        _ => Target {
            element: Some(e.token),
            ..Target::label(&e.label)
        },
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

/// The next step for `order`.
fn in_the_finder(order: &Order, did: &[Did], screen: &Snapshot) -> Option<Action> {
    // The way to the file, and its command, once the menus name the file.
    let with = |what: &Called, ready: &str, name: &dyn Fn(&str) -> String| {
        if let Some(at) = what.at.filter(|at| !is_place(shows(screen), at)) {
            return way_to(screen, at);
        }
        let it = listed(screen, what)?;
        let chosen = format!("{ready} “{}”", it.label.trim());
        match command(screen, &chosen) {
            Some(_) => command(screen, &name(&chosen)),
            None => Some(choose(it)),
        }
    };
    let same = |it: &str| it.to_string();
    match order {
        Order::Compress(what) if has_taken(did, "Compress", what) => None,
        Order::Compress(what) => with(what, "Compress", &same),
        Order::Rename(what, to) => {
            if !has_pressed(did, |l| label_key(l).starts_with("rename")) {
                return with(what, "Compress", &|_| "Rename".into());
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
            what.is_or_so(now).then(|| Action::SetValue {
                target: on(field),
                value: to,
            })
        }
        Order::Move(what, to) => {
            match (has_taken(did, "Copy", what), is_place(shows(screen), to)) {
                (true, true) => command(screen, MOVE_HERE),
                (true, false) => way_to(screen, to),
                (false, here) if here && names(screen).any(|n| what.is_or_so(n)) => None,
                (false, _) => with(what, "Copy", &same),
            }
        }
    }
}

/// Whether this command was given for that file: "Copy “plan.txt”".
fn has_taken(did: &[Did], command: &str, what: &Called) -> bool {
    let of = |l: &str| {
        let it = l.trim().strip_prefix(command)?.trim_start();
        Some(what.is_or_so(it.strip_prefix('“')?.strip_suffix('”')?))
    };
    has_pressed(did, |l| of(l) == Some(true))
}

/// What to say once the folder in front shows that the order in `request` is
/// carried out. With the file moved and in front of it, a small model began again.
pub(super) fn is_done(request: &str, did: &[Did], screen: Option<&Snapshot>) -> Option<String> {
    /// The Finder asks when a file of that name is there already.
    const ASKS: [&str; 3] = ["Replace", "Keep Both", "Stop"];
    let screen = screen.filter(|s| is_finder(s))?;
    let asks = |e: &Element| {
        e.role == Role::Dialog
            || e.role == Role::Button && ASKS.iter().any(|a| e.label.trim() == *a)
    };
    if screen.elements.iter().any(asks) {
        return None;
    }
    let named = |is: &dyn Fn(&str) -> bool| {
        let mut files = in_view(screen).filter(|e| matches!(e.role, Role::Row | Role::Image));
        let it = files.find(|e| is(e.label.trim()))?;
        Some(it.label.trim().to_string())
    };
    let (_, false) = first_of(request) else {
        return None;
    };
    match order(request)? {
        Order::Compress(what) if has_taken(did, "Compress", &what) => {
            let it = listed(screen, &what)?.label.trim().to_lowercase();
            let zip = named(&|n| is_zip_of(n, &it))?;
            Some(format!("“{zip}” is there."))
        }
        Order::Rename(what, to) => {
            let is_here = what.at.is_none_or(|at| is_place(shows(screen), at));
            let wrote = worked(did).any(|a| matches!(a, Action::SetValue { .. }));
            if !is_here || !wrote || names(screen).any(|n| what.is_or_so(n)) {
                return None;
            }
            let new = Called::only(to);
            let it = named(&|n| new.is_or_so(n))?;
            Some(format!("It is called “{it}” now."))
        }
        Order::Move(what, to) if is_place(shows(screen), to) => {
            let moved =
                has_taken(did, "Copy", &what) && has_pressed(did, |l| l.trim() == MOVE_HERE);
            let it = named(&|n| what.is_or_so(n)).filter(|_| moved)?;
            Some(format!("“{it}” is in “{to}” now."))
        }
        _ => None,
    }
}

fn is_finder(screen: &Snapshot) -> bool {
    let app = screen.apps.first();
    app.and_then(|(_, a)| a.bundle_id.as_deref())
        .is_some_and(|b| b.eq_ignore_ascii_case(FINDER))
}

/// Is that what "Compress" makes of `it`? "Photos.zip", or "Photos 2.zip" if
/// there was one. `it` is in lower case.
fn is_zip_of(name: &str, it: &str) -> bool {
    let but = ending(it).map_or(it, |e| &it[..it.len() - e.len()]);
    let name = name.trim().to_lowercase();
    name.ends_with(".zip") && name.starts_with(but)
}

/// Whether the folder in front shows that the order in `request` is not carried
/// out. What is further down in a long list may not be told, so a command
/// that was given for the right file is believed.
pub(super) fn is_not_done(request: &str, did: &[Did], screen: &Snapshot) -> bool {
    if !is_finder(screen) || !screen.elements.iter().any(is_view) {
        return false;
    }
    let has = |is: &dyn Fn(&str) -> bool| names(screen).any(is);
    let is_moved = has_pressed(did, |l| l.trim() == MOVE_HERE);
    let (first, then) = first_of(request);
    match order(first) {
        Some(Order::Compress(what)) => listed(screen, &what).is_some_and(|it| {
            let it = it.label.trim().to_lowercase();
            !has_taken(did, "Compress", &what) && !has(&|n| is_zip_of(n, &it))
        }),
        Some(Order::Rename(what, to)) => {
            let new = Called::only(to);
            listed(screen, &what).is_some() && !has(&|n| new.is_or_so(n))
        }
        Some(Order::Move(what, to)) if is_place(shows(screen), to) => {
            !is_moved && !has(&|n| what.is_or_so(n))
        }
        // It went to another folder.
        Some(Order::Move(what, _)) if is_moved && !then => has(&|n| what.is_or_so(n)),
        Some(Order::Move(what, _)) => what.at.is_some() && listed(screen, &what).is_some(),
        None => false,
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
        let called = |names: &[&str], at| Called {
            names: names.iter().map(|n| n.to_string()).collect(),
            at,
        };
        let (documents, downloads) = (Some("Documents"), Some("Downloads"));
        for (request, want) in [
            (
                "compress the folder Photos in Documents",
                Some(Order::Compress(called(
                    &["folder Photos", "Photos"],
                    documents,
                ))),
            ),
            (
                "Please zip my Photos folder.",
                Some(Order::Compress(called(&["Photos folder", "Photos"], None))),
            ),
            (
                "rename the folder Summer in Documents to Holiday",
                Some(Order::Rename(
                    called(&["folder Summer", "Summer"], documents),
                    "Holiday".into(),
                )),
            ),
            (
                "Rename draft.txt to “plan and budget.txt” in my Documents folder, please",
                Some(Order::Rename(
                    called(&["draft.txt"], documents),
                    "plan and budget.txt".into(),
                )),
            ),
            (
                "move invoice.pdf from Downloads to Documents",
                Some(Order::Move(
                    called(&["invoice.pdf"], downloads),
                    "Documents",
                )),
            ),
            (
                "can you move the file called \"to do.txt\" to the desktop?",
                Some(Order::Move(
                    called(&["file called \"to do.txt", "to do.txt"], None),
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
        // A slow Mac may miss the click that chooses it, but not for ever.
        let missed = step(PHOTOS, &[done(it.clone())], Some(&other));
        assert_eq!(missed.as_ref().map(told).as_deref(), Some("menu Photos"));
        let twice = [done(it.clone()), done(it)];
        assert_eq!(step(PHOTOS, &twice, Some(&other)), None);
        // It is in another folder, it is not there, or there is more than one.
        let elsewhere = finder("Downloads", &["Photos"], &[]);
        let way = step(PHOTOS, &[], Some(&elsewhere));
        assert_eq!(way.as_ref().map(told).as_deref(), Some("press Documents"));
        let gone = finder("Documents", &["budget.txt"], &[]);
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
            s.elements[0].label.clear();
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
        // It has no name of its own, and no step may ask for one.
        let Some(Action::SetValue { target, .. }) = step(summer, &pressed, Some(&open("Summer")))
        else {
            panic!("a new name");
        };
        assert_eq!((target.label, target.element.is_some()), (None, true));
    }

    #[test]
    fn what_is_renamed_is_what_was_named() {
        const SUMMER: &str = "rename the folder Summer in Documents to Holiday";
        let files = ["budget.txt", "Summer"];
        let other = finder("Documents", &files, &["Compress “budget.txt”", "Rename"]);
        let it = step(SUMMER, &[], Some(&other)).expect("a step");
        assert_eq!(told(&it), "menu Summer");
        let chosen = finder("Documents", &files, &["Compress “Summer”", "Rename"]);
        let then = step(SUMMER, &[done(it.clone())], Some(&chosen)).expect("a step");
        assert_eq!(told(&then), "press Rename");
        // Then the field for the name has to be there.
        assert_eq!(step(SUMMER, &[done(it), done(then)], Some(&chosen)), None);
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
        assert_eq!(next(&not_yet).as_deref(), Some("press Downloads"));
        assert_eq!(next(&here).as_deref(), Some("menu invoice.pdf"));
        assert_eq!(next(&chosen).as_deref(), Some("press Copy “invoice.pdf”"));
        assert_eq!(next(&chosen).as_deref(), Some("press Documents"));
        assert_eq!(next(&there).as_deref(), Some("press Move Item Here"));
        assert_eq!(next(&moved), None);
        // Nothing was copied: what would be moved here?
        let first = step(MOVE, &[], Some(&there));
        assert_eq!(first.as_ref().map(told).as_deref(), Some("press Downloads"));
        // It is there already.
        assert_eq!(step(MOVE, &[], Some(&moved)), None);
    }

    #[test]
    fn a_folder_that_the_sidebar_lacks_is_in_the_home_folder() {
        const MOVE: &str = "move old-notes.txt from Documents to my Pictures folder";
        let mut did = Vec::new();
        let mut next = |s: &Snapshot| {
            let it = step(MOVE, &did, Some(s))?;
            let count = match &it {
                Action::Click { count, .. } => *count,
                _ => 1,
            };
            let told = told(&it);
            did.push(done(it));
            Some((told, count))
        };
        let files = ["old-notes.txt", "Pictures 2026"];
        let here = finder("Documents", &files, &["Copy “old-notes.txt”"]);
        let home = ["Desktop", "Documents", "Downloads", "Pictures", "Public"];
        let home = finder("runner", &home, &[]);
        let there = finder("Pictures", &["Photos Library"], &[MOVE_HERE]);
        let said = |s: &str, n| Some((s.to_string(), n));
        assert_eq!(next(&here), said("press Copy “old-notes.txt”", 1));
        assert_eq!(next(&here), said("key cmd+shift+h", 1));
        assert_eq!(next(&home), said("menu Pictures", 2));
        assert_eq!(next(&there), said("press Move Item Here", 1));
        // Another folder with such a name is not that one.
        let wrong = finder("Pictures 2026", &["old-notes.txt", "one.txt"], &[]);
        assert!(is_not_done(MOVE, &did, &wrong));
        let right = finder("Pictures", &["old-notes.txt", "Photos Library"], &[]);
        assert!(!is_not_done(MOVE, &did, &right));
        let told = "“old-notes.txt” is in “Pictures” now.";
        assert_eq!(is_done(MOVE, &did, Some(&right)).as_deref(), Some(told));
        // The home folder has none that is called so.
        let videos = step("move a.txt to my Videos", &did[..1], Some(&home));
        assert_eq!(videos, None);
    }

    #[test]
    fn what_comes_after_the_first_step_is_left_to_the_model() {
        for (request, first, then) in [
            (
                "rename a.txt to b.txt and open it",
                "rename a.txt to b.txt",
                true,
            ),
            (
                "Move a to Music, then show me that.",
                "Move a to Music",
                true,
            ),
            ("zip a and then move the zip to b", "zip a", true),
            (
                "rename a to Read and Write",
                "rename a to Read and Write",
                false,
            ),
            ("zip salt, and pepper", "zip salt, and pepper", false),
        ] {
            assert_eq!(first_of(request), (first, then), "{request}");
        }
        const BOTH: &str = "rename errands.txt in Documents to old.txt and open it";
        let chosen = finder(
            "Documents",
            &["errands.txt"],
            &["Compress “errands.txt”", "Rename"],
        );
        let it = step(BOTH, &[], Some(&chosen)).expect("a step");
        assert_eq!(told(&it), "press Rename");
        let did = [
            done(it),
            done(Action::SetValue {
                target: Target::default(),
                value: "old.txt".into(),
            }),
        ];
        let named = finder("Documents", &["old.txt"], &["Compress “old.txt”", "Rename"]);
        assert_eq!(step(BOTH, &did, Some(&named)), None);
        assert_eq!(is_done(BOTH, &did, Some(&named)), None);
        assert!(!is_not_done(BOTH, &did, &named));
        assert!(is_not_done(BOTH, &[], &chosen));
        // Moved, and on the way to the next thing.
        const MOVE: &str = "move a.txt to Documents and then open the Downloads folder";
        let pressed = |l: &str| {
            done(Action::Press {
                target: Target::label(l),
            })
        };
        let moved = [pressed("Copy “a.txt”"), pressed(MOVE_HERE)];
        let next = finder("Downloads", &["a.txt"], &[]);
        assert_eq!(step(MOVE, &moved, Some(&next)), None);
        assert!(!is_not_done(MOVE, &moved, &next));
    }

    #[test]
    fn what_the_folder_shows_is_done() {
        let pressed = |label: &str| {
            done(Action::Press {
                target: Target::label(label),
            })
        };
        let says = |request: &str, did: &[Did], s: &Snapshot| is_done(request, did, Some(s));
        const MOVE: &str = "move invoice.pdf from Downloads to Documents";
        let there = finder("Documents", &["budget.txt", "invoice.pdf"], &[]);
        let moved = [pressed("Copy “invoice.pdf”"), pressed(MOVE_HERE)];
        let told = "“invoice.pdf” is in “Documents” now.";
        assert_eq!(says(MOVE, &moved, &there).as_deref(), Some(told));
        // It was there before, it is not there yet, or the Finder has a question.
        assert_eq!(says(MOVE, &moved[..1], &there), None);
        let not_yet = finder("Documents", &["budget.txt"], &[]);
        assert_eq!(says(MOVE, &moved, &not_yet), None);
        let mut asks = there.clone();
        asks.elements[1].role = Role::Button;
        asks.elements[1].label = "Keep Both".into();
        assert_eq!(says(MOVE, &moved, &asks), None);

        const PHOTOS: &str = "compress the folder Photos in Documents";
        let zip = finder("Documents", &["Photos", "Photos.zip"], &[]);
        let did = [pressed("Compress “Photos”")];
        let told = "“Photos.zip” is there.";
        assert_eq!(says(PHOTOS, &did, &zip).as_deref(), Some(told));
        assert_eq!(says(PHOTOS, &[], &zip), None);
        let before = finder("Documents", &["budget.txt", "Photos"], &[]);
        assert_eq!(says(PHOTOS, &did, &before), None);

        const SUMMER: &str = "rename the folder Summer in Documents to Holiday";
        let did = [
            pressed("Rename"),
            done(Action::SetValue {
                target: Target::default(),
                value: "Holiday".into(),
            }),
        ];
        let new = finder("Documents", &["budget.txt", "Holiday"], &[]);
        let told = "It is called “Holiday” now.";
        assert_eq!(says(SUMMER, &did, &new).as_deref(), Some(told));
        assert_eq!(says(SUMMER, &did[..1], &new), None);
        let both = finder("Documents", &["Holiday", "Summer"], &[]);
        assert_eq!(says(SUMMER, &did, &both), None);
        let elsewhere = finder("Downloads", &["Holiday"], &[]);
        assert_eq!(says(SUMMER, &did, &elsewhere), None);
        assert_eq!(says("open Documents", &did, &new), None);
    }

    #[test]
    fn what_the_folder_speaks_against_is_not_done() {
        let pressed = |label: &str| {
            done(Action::Press {
                target: Target::label(label),
            })
        };
        let says = |request: &str, did: &[Did], folder: &str, files: &[&str]| {
            is_not_done(request, did, &finder(folder, files, &[]))
        };
        const MOVE: &str = "move invoice.pdf from Downloads to Documents";
        assert!(says(MOVE, &[], "Documents", &["budget.txt"]));
        assert!(says(MOVE, &[], "Downloads", &["a.pdf", "invoice.pdf"]));
        assert!(!says(MOVE, &[], "Documents", &["a.pdf", "invoice.pdf"]));
        assert!(!says(MOVE, &[], "Downloads", &["a.pdf"]));
        assert!(!says(MOVE, &[], "runner", &["invoice.pdf"]));
        // It may be further down in a long list.
        let here = [pressed(MOVE_HERE)];
        assert!(!says(MOVE, &here, "Documents", &["budget.txt"]));

        const SUMMER: &str = "rename the folder Summer in Documents to Holiday";
        assert!(says(SUMMER, &[], "Documents", &["budget.txt", "Summer"]));
        assert!(!says(SUMMER, &[], "Documents", &["budget.txt", "Holiday"]));
        assert!(!says(
            "rename a to b",
            &[],
            "Documents",
            &["a.txt", "b.txt"]
        ));

        const PHOTOS: &str = "compress the folder Photos in Documents";
        let other = [pressed("Compress “budget.txt”")];
        let files = ["budget.txt", "budget.txt.zip", "Photos"];
        assert!(says(PHOTOS, &other, "Documents", &files));
        let right = [pressed("Compress “Photos”")];
        assert!(!says(PHOTOS, &right, "Documents", &files));
        assert!(!says(PHOTOS, &[], "Documents", &["Photos", "Photos.zip"]));
        let text = ["budget.txt", "budget.txt.zip"];
        assert!(!says("zip budget.txt", &[], "Documents", &text));

        // It wants something else, or another app is in front.
        assert!(!says("open my Downloads", &[], "Downloads", &["a.pdf"]));
        let mut page = finder("Documents", &["budget.txt"], &[]);
        page.apps[0].1.bundle_id = Some("com.apple.Safari".into());
        assert!(!is_not_done(MOVE, &[], &page));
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
