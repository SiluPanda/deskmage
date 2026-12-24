//! macOS virtual key codes (`kVK_*`) for deskmage keys, and back.
//!
//! Characters use the ANSI (US) positions. That only matters for shortcuts
//! (`cmd+t`); text is typed as Unicode and is layout-independent.

use deskmage_core::keys::{Key, Modifier, NamedKey};

/// `kVK_Escape`.
pub const ESCAPE: u16 = 53;

const CHARS: &[(char, u16)] = &[
    ('a', 0),
    ('s', 1),
    ('d', 2),
    ('f', 3),
    ('h', 4),
    ('g', 5),
    ('z', 6),
    ('x', 7),
    ('c', 8),
    ('v', 9),
    ('b', 11),
    ('q', 12),
    ('w', 13),
    ('e', 14),
    ('r', 15),
    ('y', 16),
    ('t', 17),
    ('1', 18),
    ('2', 19),
    ('3', 20),
    ('4', 21),
    ('6', 22),
    ('5', 23),
    ('=', 24),
    ('9', 25),
    ('7', 26),
    ('-', 27),
    ('8', 28),
    ('0', 29),
    (']', 30),
    ('o', 31),
    ('u', 32),
    ('[', 33),
    ('i', 34),
    ('p', 35),
    ('l', 37),
    ('j', 38),
    ('\'', 39),
    ('k', 40),
    (';', 41),
    ('\\', 42),
    (',', 43),
    ('/', 44),
    ('n', 45),
    ('m', 46),
    ('.', 47),
    (' ', 49),
    ('`', 50),
];

const FKEYS: [u16; 20] = [
    122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90,
];

fn named(k: NamedKey) -> Option<u16> {
    Some(match k {
        NamedKey::Return => 36,
        NamedKey::Tab => 48,
        NamedKey::Space => 49,
        NamedKey::Escape => ESCAPE,
        NamedKey::Delete => 51,
        NamedKey::ForwardDelete => 117,
        NamedKey::Up => 126,
        NamedKey::Down => 125,
        NamedKey::Left => 123,
        NamedKey::Right => 124,
        NamedKey::Home => 115,
        NamedKey::End => 119,
        NamedKey::PageUp => 116,
        NamedKey::PageDown => 121,
        NamedKey::F(n) if (1..=20).contains(&n) => FKEYS[usize::from(n - 1)],
        NamedKey::F(_) => return None,
    })
}

fn modifier(m: Modifier) -> u16 {
    match m {
        Modifier::Command => 55,
        Modifier::Shift => 56,
        Modifier::Alt => 58,
        Modifier::Control => 59,
        Modifier::Function => 63,
    }
}

/// The virtual key code for `key`, if it has one.
pub fn keycode(key: Key) -> Option<u16> {
    match key {
        Key::Named(k) => named(k),
        Key::Modifier(m) => Some(modifier(m)),
        Key::Char(c) => {
            let c = c.to_ascii_lowercase();
            CHARS.iter().find(|(ch, _)| *ch == c).map(|(_, code)| *code)
        }
    }
}

/// The key a physical key code stands for (right-hand modifiers map to
/// their modifier; keypad Enter to Return).
pub fn key_for_code(code: u16) -> Option<Key> {
    let m = match code {
        55 | 54 => Some(Modifier::Command),
        56 | 60 => Some(Modifier::Shift),
        58 | 61 => Some(Modifier::Alt),
        59 | 62 => Some(Modifier::Control),
        63 => Some(Modifier::Function),
        _ => None,
    };
    if let Some(m) = m {
        return Some(Key::Modifier(m));
    }
    if code == 76 {
        return Some(Key::Named(NamedKey::Return));
    }
    let named_keys = [
        NamedKey::Return,
        NamedKey::Tab,
        NamedKey::Escape,
        NamedKey::Delete,
        NamedKey::ForwardDelete,
        NamedKey::Up,
        NamedKey::Down,
        NamedKey::Left,
        NamedKey::Right,
        NamedKey::Home,
        NamedKey::End,
        NamedKey::PageUp,
        NamedKey::PageDown,
    ];
    if let Some(k) = named_keys.into_iter().find(|k| named(*k) == Some(code)) {
        return Some(Key::Named(k));
    }
    if let Some(i) = FKEYS.iter().position(|c| *c == code) {
        return Some(Key::Named(NamedKey::F(i as u8 + 1)));
    }
    if code == 49 {
        return Some(Key::Named(NamedKey::Space));
    }
    CHARS
        .iter()
        .find(|(_, c)| *c == code)
        .map(|(ch, _)| Key::Char(*ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_named_key_and_modifier_round_trips() {
        let mut keys: Vec<Key> = vec![
            Key::Named(NamedKey::Return),
            Key::Named(NamedKey::Tab),
            Key::Named(NamedKey::Space),
            Key::Named(NamedKey::Escape),
            Key::Named(NamedKey::Delete),
            Key::Named(NamedKey::ForwardDelete),
            Key::Named(NamedKey::Up),
            Key::Named(NamedKey::Down),
            Key::Named(NamedKey::Left),
            Key::Named(NamedKey::Right),
            Key::Named(NamedKey::Home),
            Key::Named(NamedKey::End),
            Key::Named(NamedKey::PageUp),
            Key::Named(NamedKey::PageDown),
        ];
        keys.extend((1..=20).map(|n| Key::Named(NamedKey::F(n))));
        keys.extend(Modifier::ALL.map(Key::Modifier));
        keys.extend(
            "abcdefghijklmnopqrstuvwxyz0123456789-=[];',./\\`"
                .chars()
                .map(Key::Char),
        );
        let mut codes = std::collections::HashSet::new();
        for k in keys {
            let code = keycode(k).unwrap_or_else(|| panic!("{k:?} has no key code"));
            assert!(codes.insert(code), "{k:?} shares code {code}");
            assert_eq!(key_for_code(code), Some(k), "code {code}");
        }
    }

    #[test]
    fn shortcuts_ignore_case_and_escape_is_53() {
        assert_eq!(keycode(Key::Char('T')), keycode(Key::Char('t')));
        assert_eq!(keycode(Key::Char('t')), Some(17));
        assert_eq!(keycode(Key::Named(NamedKey::Escape)), Some(ESCAPE));
        assert_eq!(key_for_code(ESCAPE), Some(Key::Named(NamedKey::Escape)));
        assert_eq!(key_for_code(54), Some(Key::Modifier(Modifier::Command)));
        assert_eq!(key_for_code(76), Some(Key::Named(NamedKey::Return)));
        assert_eq!(keycode(Key::Named(NamedKey::F(21))), None);
        assert_eq!(keycode(Key::Char('é')), None);
    }
}
