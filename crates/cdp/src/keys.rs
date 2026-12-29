//! Key combos as a browser tab takes them over DevTools, so a page gets
//! Return, Tab or a shortcut without any OS input (a headless or
//! background tab has no keyboard focus to receive OS input).
//!
//! Keys a page receives become `Input.dispatchKeyEvent`s: modifier downs,
//! the key, the ups, as a keyboard sends them. On macOS the browser, not
//! the page, turns ⌘A or ⌥⌫ into editing commands, so those travel with
//! the event (`commands`), the way Playwright sends them.
//!
//! Chrome never runs its own shortcuts for DevTools key events. So:
//! * reload, back and forward, which a page may take for itself (⌘[
//!   outdents in a web code editor), go to the page first; if it leaves
//!   the key alone, the caller does what the browser would
//!   ([`BrowserAction`]);
//! * the shortcuts a page never receives (new tab, close tab, address
//!   bar, tab switching, zoom, find) are refused rather than sent to a
//!   page that would ignore them.

use deskmage_core::keys::{Key, KeyCombo, Modifier, NamedKey};
use serde_json::{Value, json};

/// What a combo means to a browser tab.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyPlan {
    /// `Input.dispatchKeyEvent` parameters, in order, and what the browser
    /// does with the key if the page does not consume it.
    Page {
        events: Vec<Value>,
        unhandled: Option<BrowserAction>,
    },
    /// The browser's own shortcut: pages never receive it.
    BrowserOnly,
    /// No DOM key: the fn modifier, F25 and up.
    Unmappable,
}

/// A browser default for a key, which DevTools performs directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserAction {
    Reload,
    Back,
    Forward,
}

/// DevTools modifier bits.
const ALT: u8 = 1;
const CTRL: u8 = 2;
const META: u8 = 4;
const SHIFT: u8 = 8;

/// One physical key as DevTools describes it.
#[derive(Clone, Debug, PartialEq)]
struct DomKey {
    key: String,
    code: String,
    vk: u32,
    /// What it types (with the modifiers held), if anything.
    text: Option<String>,
    /// 1: a modifier on the left of the keyboard.
    location: u8,
}

const SHIFTED_DIGITS: &[u8; 10] = b")!@#$%^&*(";

fn punctuation(c: char) -> Option<(&'static str, u32, char)> {
    Some(match c {
        '-' => ("Minus", 189, '_'),
        '=' => ("Equal", 187, '+'),
        '[' => ("BracketLeft", 219, '{'),
        ']' => ("BracketRight", 221, '}'),
        '\\' => ("Backslash", 220, '|'),
        ';' => ("Semicolon", 186, ':'),
        '\'' => ("Quote", 222, '"'),
        ',' => ("Comma", 188, '<'),
        '.' => ("Period", 190, '>'),
        '/' => ("Slash", 191, '?'),
        '`' => ("Backquote", 192, '~'),
        _ => return None,
    })
}

fn named(k: NamedKey) -> Option<DomKey> {
    let (key, code, vk, text): (String, String, u32, Option<&str>) = match k {
        NamedKey::Return => ("Enter".into(), "Enter".into(), 13, Some("\r")),
        NamedKey::Tab => ("Tab".into(), "Tab".into(), 9, None),
        NamedKey::Space => (" ".into(), "Space".into(), 32, Some(" ")),
        NamedKey::Escape => ("Escape".into(), "Escape".into(), 27, None),
        NamedKey::Delete => ("Backspace".into(), "Backspace".into(), 8, None),
        NamedKey::ForwardDelete => ("Delete".into(), "Delete".into(), 46, None),
        NamedKey::Up => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
        NamedKey::Down => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
        NamedKey::Left => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
        NamedKey::Right => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
        NamedKey::Home => ("Home".into(), "Home".into(), 36, None),
        NamedKey::End => ("End".into(), "End".into(), 35, None),
        NamedKey::PageUp => ("PageUp".into(), "PageUp".into(), 33, None),
        NamedKey::PageDown => ("PageDown".into(), "PageDown".into(), 34, None),
        NamedKey::F(n @ 1..=24) => (format!("F{n}"), format!("F{n}"), 111 + u32::from(n), None),
        NamedKey::F(_) => return None,
    };
    Some(DomKey {
        key,
        code,
        vk,
        text: text.map(str::to_string),
        location: 0,
    })
}

fn character(c: char, shift: bool) -> Option<DomKey> {
    let (code, vk, shifted) = if c.is_ascii_lowercase() {
        (
            format!("Key{}", c.to_ascii_uppercase()),
            u32::from(c.to_ascii_uppercase()),
            c.to_ascii_uppercase(),
        )
    } else if let Some(d) = c.to_digit(10) {
        (
            format!("Digit{c}"),
            u32::from(c),
            char::from(SHIFTED_DIGITS[d as usize]),
        )
    } else {
        let (code, vk, s) = punctuation(c)?;
        (code.to_string(), vk, s)
    };
    let typed = if shift { shifted } else { c };
    Some(DomKey {
        key: typed.to_string(),
        code,
        vk,
        text: Some(typed.to_string()),
        location: 0,
    })
}

fn modifier_key(m: Modifier) -> Option<(DomKey, u8)> {
    let (key, code, vk, bit) = match m {
        Modifier::Command => ("Meta", "MetaLeft", 91, META),
        Modifier::Control => ("Control", "ControlLeft", 17, CTRL),
        Modifier::Alt => ("Alt", "AltLeft", 18, ALT),
        Modifier::Shift => ("Shift", "ShiftLeft", 16, SHIFT),
        Modifier::Function => return None,
    };
    Some((
        DomKey {
            key: key.into(),
            code: code.into(),
            vk,
            text: None,
            location: 1,
        },
        bit,
    ))
}

enum Level {
    /// Reserved by the browser.
    Browser,
    /// The page's, then this if unhandled.
    Default(BrowserAction),
}

/// The browser's own shortcuts, and its navigation defaults.
fn browser_level(combo: &KeyCombo, mac: bool) -> Option<Level> {
    let m = combo.mods;
    let only =
        |list: &[Modifier]| m.iter().count() == list.len() && list.iter().all(|x| m.contains(*x));
    // ⌘ on a Mac, Ctrl elsewhere.
    let primary = if mac {
        Modifier::Command
    } else {
        Modifier::Control
    };
    let default = |a| Some(Level::Default(a));
    match combo.key {
        Key::Named(NamedKey::F(5)) if !mac && m.is_empty() => {
            return default(BrowserAction::Reload);
        }
        Key::Char('r') if only(&[primary]) || only(&[primary, Modifier::Shift]) => {
            return default(BrowserAction::Reload);
        }
        Key::Char('[') if mac && only(&[Modifier::Command]) => {
            return default(BrowserAction::Back);
        }
        Key::Char(']') if mac && only(&[Modifier::Command]) => {
            return default(BrowserAction::Forward);
        }
        Key::Named(NamedKey::Left) if !mac && only(&[Modifier::Alt]) => {
            return default(BrowserAction::Back);
        }
        Key::Named(NamedKey::Right) if !mac && only(&[Modifier::Alt]) => {
            return default(BrowserAction::Forward);
        }
        // Tab switching.
        Key::Named(NamedKey::Tab) if m.contains(Modifier::Control) => {
            return Some(Level::Browser);
        }
        Key::Named(NamedKey::Left | NamedKey::Right)
            if mac && only(&[Modifier::Command, Modifier::Alt]) =>
        {
            return Some(Level::Browser);
        }
        Key::Named(NamedKey::PageUp | NamedKey::PageDown)
            if !mac && m.contains(Modifier::Control) =>
        {
            return Some(Level::Browser);
        }
        _ => {}
    }
    if !m.contains(primary) {
        return None;
    }
    let reserved = match combo.key {
        // New tab or window, close, quit, reopen, address bar, find,
        // zoom, tab by number, history, downloads, bookmarks.
        Key::Char(c) => {
            "tnwqlfdhjy=-0123456789".contains(c)
                || (m.contains(Modifier::Shift) && "[]b".contains(c))
        }
        _ => false,
    };
    reserved.then_some(Level::Browser)
}

/// The editing commands macOS's key bindings attach to a key (without the
/// ones that insert text, which the event's own text does).
fn mac_commands(combo: &KeyCombo, code: &str) -> &'static [&'static str] {
    let m = combo.mods;
    let (shift, alt, cmd, ctrl) = (
        m.contains(Modifier::Shift),
        m.contains(Modifier::Alt),
        m.contains(Modifier::Command),
        m.contains(Modifier::Control),
    );
    if ctrl {
        return &[];
    }
    match (shift, alt, cmd, code) {
        (_, false, false, "Backspace") => &["deleteBackward"],
        (_, false, false, "Delete") => &["deleteForward"],
        (_, false, false, "Escape") => &["cancelOperation"],
        (false, false, false, "ArrowUp") => &["moveUp"],
        (false, false, false, "ArrowDown") => &["moveDown"],
        (false, false, false, "ArrowLeft") => &["moveLeft"],
        (false, false, false, "ArrowRight") => &["moveRight"],
        (true, false, false, "ArrowUp") => &["moveUpAndModifySelection"],
        (true, false, false, "ArrowDown") => &["moveDownAndModifySelection"],
        (true, false, false, "ArrowLeft") => &["moveLeftAndModifySelection"],
        (true, false, false, "ArrowRight") => &["moveRightAndModifySelection"],
        (false, false, false, "Home") => &["scrollToBeginningOfDocument"],
        (false, false, false, "End") => &["scrollToEndOfDocument"],
        (false, false, false, "PageUp") => &["scrollPageUp"],
        (false, false, false, "PageDown") => &["scrollPageDown"],
        (true, false, false, "Home") => &["moveToBeginningOfDocumentAndModifySelection"],
        (true, false, false, "End") => &["moveToEndOfDocumentAndModifySelection"],
        (true, false, false, "PageUp") => &["pageUpAndModifySelection"],
        (true, false, false, "PageDown") => &["pageDownAndModifySelection"],
        (false, true, false, "Backspace") => &["deleteWordBackward"],
        (false, true, false, "Delete") => &["deleteWordForward"],
        (false, true, false, "ArrowLeft") => &["moveWordLeft"],
        (false, true, false, "ArrowRight") => &["moveWordRight"],
        (true, true, false, "ArrowLeft") => &["moveWordLeftAndModifySelection"],
        (true, true, false, "ArrowRight") => &["moveWordRightAndModifySelection"],
        (false, true, false, "ArrowUp") => &["moveBackward", "moveToBeginningOfParagraph"],
        (false, true, false, "ArrowDown") => &["moveForward", "moveToEndOfParagraph"],
        (false, false, true, "Backspace") => &["deleteToBeginningOfLine"],
        (false, false, true, "ArrowUp") => &["moveToBeginningOfDocument"],
        (false, false, true, "ArrowDown") => &["moveToEndOfDocument"],
        (false, false, true, "ArrowLeft") => &["moveToLeftEndOfLine"],
        (false, false, true, "ArrowRight") => &["moveToRightEndOfLine"],
        (true, false, true, "ArrowUp") => &["moveToBeginningOfDocumentAndModifySelection"],
        (true, false, true, "ArrowDown") => &["moveToEndOfDocumentAndModifySelection"],
        (true, false, true, "ArrowLeft") => &["moveToLeftEndOfLineAndModifySelection"],
        (true, false, true, "ArrowRight") => &["moveToRightEndOfLineAndModifySelection"],
        (false, false, true, "KeyA") => &["selectAll"],
        (false, false, true, "KeyC") => &["copy"],
        (false, false, true, "KeyX") => &["cut"],
        (false, false, true, "KeyV") => &["paste"],
        (false, false, true, "KeyZ") => &["undo"],
        (true, false, true, "KeyZ") => &["redo"],
        _ => &[],
    }
}

/// Without a native key code: with one, Chrome on a Mac makes a key press of
/// its own out of it, and its menu takes what the page leaves alone.
fn event(kind: &str, k: &DomKey, modifiers: u8, text: Option<&str>, commands: &[&str]) -> Value {
    let mut e = json!({
        "type": kind,
        "modifiers": modifiers,
        "key": k.key,
        "code": k.code,
        "windowsVirtualKeyCode": k.vk,
    });
    if let Some(t) = text {
        e["text"] = json!(t);
        e["unmodifiedText"] = json!(t);
    }
    if k.location != 0 {
        e["location"] = json!(k.location);
    }
    if !commands.is_empty() {
        e["commands"] = json!(commands);
    }
    e
}

/// How a tab takes `combo`. `mac`: the browser runs on macOS (⌘
/// shortcuts, key-binding commands).
pub fn plan(combo: &KeyCombo, mac: bool) -> KeyPlan {
    let unhandled = match browser_level(combo, mac) {
        Some(Level::Browser) => return KeyPlan::BrowserOnly,
        Some(Level::Default(a)) => Some(a),
        None => None,
    };
    let m = combo.mods;
    let shift = m.contains(Modifier::Shift);
    // A lone modifier counts as held while it is down.
    let (main, own) = match combo.key {
        Key::Named(n) => (named(n), 0),
        Key::Char(c) => (character(c, shift), 0),
        Key::Modifier(md) => match modifier_key(md) {
            Some((k, bit)) => (Some(k), bit),
            None => (None, 0),
        },
    };
    let Some(main) = main else {
        return KeyPlan::Unmappable;
    };
    let mut held = Vec::new();
    for md in m.iter() {
        match modifier_key(md) {
            Some((_, bit)) if bit == own => {}
            Some(k) => held.push(k),
            None => return KeyPlan::Unmappable,
        }
    }
    let all: u8 = held.iter().fold(0, |b, (_, bit)| b | bit);
    // ⌘, Ctrl and ⌥ chords type nothing (⌥ would type a symbol or a dead
    // key on a Mac; the shortcut is what is meant).
    let text = if all & (META | CTRL | ALT) == 0 {
        main.text.as_deref()
    } else {
        None
    };
    let commands: &[&str] = if mac {
        mac_commands(combo, &main.code)
    } else {
        &[]
    };
    let mut events = Vec::new();
    let mut bits = 0;
    for (k, bit) in &held {
        bits |= bit;
        events.push(event("rawKeyDown", k, bits, None, &[]));
    }
    let down = if text.is_some() {
        "keyDown"
    } else {
        "rawKeyDown"
    };
    events.push(event(down, &main, all | own, text, commands));
    events.push(event("keyUp", &main, all, None, &[]));
    for (k, bit) in held.iter().rev() {
        bits &= !bit;
        events.push(event("keyUp", k, bits, None, &[]));
    }
    KeyPlan::Page { events, unhandled }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_of(s: &str, mac: bool) -> KeyPlan {
        plan(&s.parse().unwrap(), mac)
    }

    fn events(s: &str, mac: bool) -> Vec<Value> {
        match plan_of(s, mac) {
            KeyPlan::Page {
                events,
                unhandled: None,
            } => events,
            other => panic!("{s}: {other:?}"),
        }
    }

    fn default_of(s: &str, mac: bool) -> Option<BrowserAction> {
        match plan_of(s, mac) {
            KeyPlan::Page { unhandled, .. } => unhandled,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn return_types_a_carriage_return_down_then_up() {
        let e = events("Return", true);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0]["type"], "keyDown");
        assert_eq!(e[0]["key"], "Enter");
        assert_eq!(e[0]["code"], "Enter");
        assert_eq!(e[0]["windowsVirtualKeyCode"], 13);
        assert_eq!(e[0]["text"], "\r");
        assert!(e[0].get("commands").is_none(), "insertNewline is left out");
        assert_eq!(e[1]["type"], "keyUp");
        assert!(e[1].get("text").is_none());
    }

    #[test]
    fn modifiers_go_down_first_and_come_up_last() {
        let e = events("cmd+shift+z", true);
        let kinds: Vec<(&str, &str, u64)> = e
            .iter()
            .map(|v| {
                (
                    v["type"].as_str().unwrap(),
                    v["key"].as_str().unwrap(),
                    v["modifiers"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                ("rawKeyDown", "Meta", 4),
                ("rawKeyDown", "Shift", 12),
                ("rawKeyDown", "Z", 12),
                ("keyUp", "Z", 12),
                ("keyUp", "Shift", 4),
                ("keyUp", "Meta", 0),
            ]
        );
        assert_eq!(e[2]["commands"], json!(["redo"]));
        assert!(e[2].get("text").is_none(), "a chord types nothing");
        assert_eq!(e[0]["location"], 1);
    }

    #[test]
    fn mac_editing_shortcuts_carry_their_commands() {
        for (combo, cmd) in [
            ("cmd+a", "selectAll"),
            ("cmd+c", "copy"),
            ("cmd+v", "paste"),
            ("cmd+z", "undo"),
            ("alt+Delete", "deleteWordBackward"),
            ("cmd+Delete", "deleteToBeginningOfLine"),
            ("cmd+up", "moveToBeginningOfDocument"),
            ("pagedown", "scrollPageDown"),
            ("Delete", "deleteBackward"),
        ] {
            let e = events(combo, true);
            let main = e
                .iter()
                .find(|v| v["type"] != "keyUp" && v["location"].is_null());
            assert_eq!(main.unwrap()["commands"][0], cmd, "{combo}");
        }
        // Elsewhere the page's own key handling does it.
        assert!(events("ctrl+a", false)[1].get("commands").is_none());
    }

    #[test]
    fn characters_type_themselves_and_shift_their_symbol() {
        let e = events("a", true);
        assert_eq!(
            (e[0]["key"].as_str(), e[0]["code"].as_str()),
            (Some("a"), Some("KeyA"))
        );
        assert_eq!(e[0]["text"], "a");
        assert_eq!(e[0]["windowsVirtualKeyCode"], 65);
        let e = events("shift+1", true);
        assert_eq!(e[1]["key"], "!");
        assert_eq!(e[1]["text"], "!");
        assert_eq!(e[1]["code"], "Digit1");
        let e = events("shift+/", true);
        assert_eq!(e[1]["key"], "?");
        assert_eq!(events("Space", true)[0]["text"], " ");
        // ⌥ types nothing: the shortcut is meant, not a symbol.
        assert!(events("alt+e", true)[1].get("text").is_none());
        assert_eq!(events("f6", true)[0]["windowsVirtualKeyCode"], 117);
    }

    #[test]
    fn browser_shortcuts_are_refused_and_navigation_goes_to_the_page_first() {
        for s in [
            "cmd+t",
            "cmd+w",
            "cmd+shift+t",
            "cmd+n",
            "cmd+l",
            "cmd+f",
            "cmd+=",
            "cmd+0",
            "cmd+1",
            "ctrl+tab",
            "ctrl+shift+tab",
            "cmd+alt+right",
            "cmd+shift+]",
        ] {
            assert_eq!(plan_of(s, true), KeyPlan::BrowserOnly, "{s}");
        }
        assert_eq!(plan_of("ctrl+t", false), KeyPlan::BrowserOnly);
        assert_eq!(plan_of("ctrl+pagedown", false), KeyPlan::BrowserOnly);
        use BrowserAction::*;
        for (s, mac, want) in [
            ("cmd+r", true, Reload),
            ("cmd+shift+r", true, Reload),
            ("ctrl+r", false, Reload),
            ("f5", false, Reload),
            ("cmd+[", true, Back),
            ("cmd+]", true, Forward),
            ("alt+left", false, Back),
            ("alt+right", false, Forward),
        ] {
            assert_eq!(default_of(s, mac), Some(want), "{s}");
        }
        // The page sees the key first.
        let KeyPlan::Page { events, .. } = plan_of("cmd+[", true) else {
            unreachable!()
        };
        assert_eq!(events[1]["code"], "BracketLeft");
        assert_eq!(events[1]["modifiers"], 4);
        assert_eq!(default_of("f5", true), None, "not on a Mac");
        // A page's own shortcuts reach it, with no default.
        for s in [
            "cmd+Return",
            "cmd+s",
            "cmd+b",
            "cmd+k",
            "ctrl+Return",
            "shift+Tab",
            "ctrl+t",
        ] {
            assert_eq!(default_of(s, true), None, "{s}");
        }
    }

    #[test]
    fn a_lone_modifier_is_held_while_down() {
        // Not a parseable combo, but a combo all the same.
        let shift = KeyCombo::new(Default::default(), Key::Modifier(Modifier::Shift));
        let KeyPlan::Page { events: e, .. } = plan(&shift, true) else {
            unreachable!()
        };
        assert_eq!(e.len(), 2, "{e:?}");
        assert_eq!(
            (e[0]["key"].as_str(), e[0]["modifiers"].as_u64()),
            (Some("Shift"), Some(8))
        );
        assert_eq!(
            (e[1]["type"].as_str(), e[1]["modifiers"].as_u64()),
            (Some("keyUp"), Some(0))
        );
    }

    #[test]
    fn keys_without_a_dom_equivalent_are_unmappable() {
        assert_eq!(plan_of("fn+a", true), KeyPlan::Unmappable);
        let f25 = KeyCombo::new(Default::default(), Key::Named(NamedKey::F(25)));
        assert_eq!(plan(&f25, true), KeyPlan::Unmappable);
    }
}
