//! Keyboard model: keys, modifiers and combos such as `cmd+shift+t`.
//!
//! Combos have one canonical spelling (modifiers in the fixed order
//! `cmd, ctrl, alt, shift, fn`, lower-case characters, PascalCase named keys)
//! so the firewall and confirmation fingerprints compare like with like.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Modifier {
    Command,
    Control,
    Alt,
    Shift,
    Function,
}

impl Modifier {
    /// Canonical order.
    pub const ALL: [Modifier; 5] = [
        Modifier::Command,
        Modifier::Control,
        Modifier::Alt,
        Modifier::Shift,
        Modifier::Function,
    ];

    pub const fn bit(self) -> u8 {
        match self {
            Modifier::Command => 1,
            Modifier::Control => 2,
            Modifier::Alt => 4,
            Modifier::Shift => 8,
            Modifier::Function => 16,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Modifier::Command => "cmd",
            Modifier::Control => "ctrl",
            Modifier::Alt => "alt",
            Modifier::Shift => "shift",
            Modifier::Function => "fn",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" | "⌘" => Modifier::Command,
            "ctrl" | "control" | "⌃" => Modifier::Control,
            "alt" | "opt" | "option" | "⌥" => Modifier::Alt,
            "shift" | "⇧" => Modifier::Shift,
            "fn" | "function" => Modifier::Function,
            _ => return None,
        })
    }
}

impl fmt::Display for Modifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl Serialize for Modifier {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.name())
    }
}

impl<'de> Deserialize<'de> for Modifier {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        Modifier::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown modifier {s:?}")))
    }
}

/// A set of modifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Modifiers = Modifiers(0);

    pub const fn from_bits(bits: u8) -> Self {
        Modifiers(bits & 0x1f)
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn contains(self, m: Modifier) -> bool {
        self.0 & m.bit() != 0
    }

    pub fn insert(&mut self, m: Modifier) {
        self.0 |= m.bit();
    }

    pub const fn with(self, m: Modifier) -> Self {
        Modifiers(self.0 | m.bit())
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Modifiers in canonical order.
    pub fn iter(self) -> impl DoubleEndedIterator<Item = Modifier> {
        Modifier::ALL.into_iter().filter(move |m| self.contains(*m))
    }

    pub fn from_list(list: &[Modifier]) -> Self {
        let mut m = Modifiers::NONE;
        for x in list {
            m.insert(*x);
        }
        m
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NamedKey {
    Return,
    Tab,
    Space,
    Escape,
    /// The Mac "delete" key (backspace).
    Delete,
    ForwardDelete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// Function keys F1..=F20.
    F(u8),
}

impl NamedKey {
    fn name(self) -> String {
        match self {
            NamedKey::Return => "Return".into(),
            NamedKey::Tab => "Tab".into(),
            NamedKey::Space => "Space".into(),
            NamedKey::Escape => "Escape".into(),
            NamedKey::Delete => "Delete".into(),
            NamedKey::ForwardDelete => "ForwardDelete".into(),
            NamedKey::Up => "Up".into(),
            NamedKey::Down => "Down".into(),
            NamedKey::Left => "Left".into(),
            NamedKey::Right => "Right".into(),
            NamedKey::Home => "Home".into(),
            NamedKey::End => "End".into(),
            NamedKey::PageUp => "PageUp".into(),
            NamedKey::PageDown => "PageDown".into(),
            NamedKey::F(n) => format!("F{n}"),
        }
    }

    fn parse(s: &str) -> Option<Self> {
        let l = s.to_ascii_lowercase();
        Some(match l.as_str() {
            "return" | "enter" | "↩" => NamedKey::Return,
            "tab" | "⇥" => NamedKey::Tab,
            "space" | "spacebar" => NamedKey::Space,
            "escape" | "esc" | "⎋" => NamedKey::Escape,
            "delete" | "backspace" | "del" | "⌫" => NamedKey::Delete,
            "forwarddelete" | "forward_delete" | "fwddelete" | "⌦" => NamedKey::ForwardDelete,
            "up" | "arrowup" | "uparrow" | "↑" => NamedKey::Up,
            "down" | "arrowdown" | "downarrow" | "↓" => NamedKey::Down,
            "left" | "arrowleft" | "leftarrow" | "←" => NamedKey::Left,
            "right" | "arrowright" | "rightarrow" | "→" => NamedKey::Right,
            "home" => NamedKey::Home,
            "end" => NamedKey::End,
            "pageup" | "page_up" | "pgup" => NamedKey::PageUp,
            "pagedown" | "page_down" | "pgdn" => NamedKey::PageDown,
            _ => {
                let n: u8 = l.strip_prefix('f')?.parse().ok()?;
                if (1..=20).contains(&n) && !l[1..].starts_with('0') {
                    NamedKey::F(n)
                } else {
                    return None;
                }
            }
        })
    }
}

/// Printable characters a `key` action may name directly (US layout keys).
/// Anything else is text and belongs in a `type` action.
pub const KEY_CHARS: &str = "abcdefghijklmnopqrstuvwxyz0123456789-=[]\\;',./`";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Named(NamedKey),
    Modifier(Modifier),
}

impl Key {
    pub fn is_modifier(self) -> bool {
        matches!(self, Key::Modifier(_))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Char(c) => write!(f, "{c}"),
            Key::Named(n) => f.write_str(&n.name()),
            Key::Modifier(m) => f.write_str(m.name()),
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum KeyParseError {
    #[error("empty key combo")]
    Empty,
    #[error("unknown key {0:?}")]
    UnknownKey(String),
    #[error("duplicate modifier {0:?}")]
    DuplicateModifier(String),
    #[error("key combo {0:?} has no non-modifier key")]
    OnlyModifiers(String),
}

/// Modifiers plus exactly one non-modifier key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub mods: Modifiers,
    pub key: Key,
}

impl KeyCombo {
    pub fn new(mods: Modifiers, key: Key) -> Self {
        Self { mods, key }
    }

    pub fn named(key: NamedKey) -> Self {
        Self {
            mods: Modifiers::NONE,
            key: Key::Named(key),
        }
    }

    pub fn is_plain(&self, key: NamedKey) -> bool {
        self.mods.is_empty() && self.key == Key::Named(key)
    }
}

impl fmt::Display for KeyCombo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for m in self.mods.iter() {
            write!(f, "{}+", m.name())?;
        }
        write!(f, "{}", self.key)
    }
}

impl FromStr for KeyCombo {
    type Err = KeyParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.is_empty() {
            return Err(KeyParseError::Empty);
        }
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        let (last, mods_part) = parts.split_last().ok_or(KeyParseError::Empty)?;
        let mut mods = Modifiers::NONE;
        for p in mods_part {
            let m =
                Modifier::parse(p).ok_or_else(|| KeyParseError::UnknownKey((*p).to_string()))?;
            if mods.contains(m) {
                return Err(KeyParseError::DuplicateModifier((*p).to_string()));
            }
            mods.insert(m);
        }
        if Modifier::parse(last).is_some() {
            return Err(KeyParseError::OnlyModifiers(s.to_string()));
        }
        let key = if let Some(n) = NamedKey::parse(last) {
            Key::Named(n)
        } else {
            let mut chars = last.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => {
                    let c = c.to_ascii_lowercase();
                    if KEY_CHARS.contains(c) {
                        Key::Char(c)
                    } else {
                        return Err(KeyParseError::UnknownKey((*last).to_string()));
                    }
                }
                _ => return Err(KeyParseError::UnknownKey((*last).to_string())),
            }
        };
        Ok(KeyCombo { mods, key })
    }
}

impl Serialize for KeyCombo {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for KeyCombo {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_canonicalizes() {
        let c: KeyCombo = "Shift+CMD+T".parse().unwrap();
        assert_eq!(c.to_string(), "cmd+shift+t");
        assert_eq!("enter".parse::<KeyCombo>().unwrap().to_string(), "Return");
        assert_eq!(
            "ctrl+alt+Delete".parse::<KeyCombo>().unwrap().to_string(),
            "ctrl+alt+Delete"
        );
        assert_eq!("cmd+=".parse::<KeyCombo>().unwrap().to_string(), "cmd+=");
        assert_eq!("f12".parse::<KeyCombo>().unwrap().to_string(), "F12");
        assert_eq!(
            "option+backspace".parse::<KeyCombo>().unwrap().to_string(),
            "alt+Delete"
        );
    }

    #[test]
    fn rejects_bad_combos() {
        for bad in [
            "",
            "cmd+",
            "cmd",
            "cmd+shift",
            "cmd+cmd+a",
            "hyper+a",
            "cmd+ä",
            "f0",
            "f21",
            "f05",
            "cmd++",
        ] {
            assert!(bad.parse::<KeyCombo>().is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn canonical_form_is_stable() {
        for s in [
            "cmd+shift+t",
            "Return",
            "ctrl+Tab",
            "alt+shift+cmd+PageDown",
            "Escape",
            "cmd+[",
        ] {
            let c: KeyCombo = s.parse().unwrap();
            let again: KeyCombo = c.to_string().parse().unwrap();
            assert_eq!(c, again);
            assert_eq!(c.to_string(), again.to_string());
        }
    }
}
