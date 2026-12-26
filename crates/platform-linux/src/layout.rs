//! What the keyboard's layouts can type, and with which keys.
//!
//! On X11 deskmage presses the keys itself, so it has to know where each
//! letter is, and what is held with it. On Wayland a letter goes out as its
//! keysym, and the desktop looks for a key that has just that one in the
//! layout in use. It drops a letter that it does not find, and tells nobody.
//! Layouts still call most letters what X11 did before Unicode (`EuroSign`,
//! `Cyrillic_a`), so those keysyms are known here as well.

use x11rb::protocol::xkb::{ConnectionExt as _, ID, KeySymMap, KeyType, MapPart, VMod};
use x11rb::rust_connection::RustConnection;

use crate::capture::connect_display;
use crate::keys::{char_keysym, keysym};

/// The letters that had a keysym before Unicode gave one to each, in the
/// order of those from the first one on (a space: that one is no letter).
/// From X11's own table, which is in the public domain.
const BY_NAME: [(u32, &str); 16] = [
    (0x01a1, "Ą˘Ł ĽŚ  ŠŞŤŹ ŽŻ ą˛ł ľśˇ šşťź˝žżŔ  Ă ĹĆ Č Ę Ě  ĎĐ"),
    (0x01d1, "ŃŇ  Ő  ŘŮ Ű  Ţ ŕ  ă ĺć č ę ě  ďđńň  ő  řů ű  ţ˙"),
    (0x02a1, "Ħ    Ĥ  İ ĞĴ    ħ    ĥ  ı ğĵ        ĊĈ"),
    (0x02d5, "Ġ  Ĝ    ŬŜ      ċĉ              ġ  ĝ    ŭŝ"),
    (0x03a2, "ĸŖ ĨĻ   ĒĢŦ      ŗ ĩļ   ēģŧŊ ŋĀ      Į    Ė  Ī Ņ"),
    (0x03d2, "ŌĶ     Ų   ŨŪ ā      į    ė  ī ņōķ     ų   ũū"),
    (0x06a1, "ђѓёєѕіїјљњћќґўџ№ЂЃЁЄЅІЇЈЉЊЋЌҐЎЏюабцдефгхийклмноп"),
    (0x06d1, "ярстужвьызшэщчъЮАБЦДЕФГХИЙКЛМНОПЯРСТУЖВЬЫЗШЭЩЧЪ"),
    (0x07a1, "ΆΈΉΊΪ ΌΎΫ Ώ  ΅― άέήίϊΐόύϋΰώ     ΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠ"),
    (0x07d1, "ΡΣ ΤΥΦΧΨΩ       αβγδεζηθικλμνξοπρσςτυφχψω"),
    (0x08bc, "≤≠≥∫∴∝∞  ∇  ∼≃   ⇔⇒≡      √   ⊂⊃∩∪∧∨"),
    (0x08ef, "∂      ƒ    ←↑→↓"),
    (0x0aa9, "—– ␣ …‥⅓⅔⅕⅖⅗⅘⅙⅚℅  ‒⟨.⟩    ⅛⅜⅝⅞  ™☓ ◁▷○▯‘’“”℞‰′″"),
    (0x0ad9, "✝ ▬◀▶●▮◦▫▭△▽☆•▪▲▼☜☞♣♦♥ ✠†‡✓✗♯♭♂♀☎⌕℗‸‚„"),
    (0x13bc, "ŒœŸ"),
    (0x20ac, "€"),
];

/// The same for scripts that are in the order of Unicode: Arabic, Hebrew and
/// Thai, with how many there are.
const IN_ORDER: [(u32, char, u32); 3] = [
    (0x05ac, '\u{60c}', 71),
    (0x0ce0, '\u{5d0}', 27),
    (0x0da1, '\u{e01}', 89),
];

/// How many levels of a key a Wayland desktop can press: GNOME knows the plain
/// one, Shift and AltGr, and presses the key without either for a higher one.
const LEVELS: usize = 3;

/// The keysyms that a layout may have `c` by.
pub fn keysyms(c: char) -> impl Iterator<Item = u32> {
    let own = char_keysym(c);
    let named = BY_NAME.iter().filter_map(move |(first, letters)| {
        let at = letters.chars().position(|l| l == c)?;
        Some(first + u32::try_from(at).ok()?)
    });
    let ordered = IN_ORDER.iter().filter_map(move |(first, from, count)| {
        let at = u32::from(c).checked_sub(u32::from(*from))?;
        (at < *count).then_some(first + at)
    });
    // Latin letters never had another.
    let old = named.chain(ordered).filter(move |_| own > 0xffff);
    std::iter::once(own).chain(old)
}

/// The modifiers, as X11 counts them: Shift, and what AltGr usually is.
const SHIFT: u16 = 1;
const MOD5: u16 = 0x80;

/// A key to press, and those that are held with it (Shift, AltGr).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub keycode: u8,
    pub with: Vec<u8>,
}

/// A key in one layout: what it types level by level (plain, with Shift, with
/// AltGr, …), and which [`Kind`] says what gives which level.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Keycap {
    kind: u8,
    syms: Vec<u32>,
}

/// The modifiers that count for a key, and the levels they give. Any others
/// give the first one.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Kind {
    counts: u16,
    levels: Vec<(u16, u8)>,
}

impl Kind {
    fn level(&self, held: u16) -> usize {
        let held = held & self.counts;
        let of = self.levels.iter().find(|(mods, _)| *mods == held);
        of.map_or(0, |(_, level)| usize::from(*level))
    }
}

/// What the keys of a keyboard have on them in each of its layouts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layouts {
    /// The code of the first key; the others follow.
    first: u8,
    /// Each key's caps, layout by layout.
    keys: Vec<Vec<Keycap>>,
    kinds: Vec<Kind>,
    /// Keys that are modifiers, and which.
    modifiers: Vec<(u8, u16)>,
}

impl Layouts {
    /// Those of the X server: on Wayland that is Xwayland, which is told the
    /// same ones as every app. `None`: there is nobody to ask.
    pub fn read() -> Option<Layouts> {
        let (conn, _) = connect_display().ok()?;
        let xkb = conn.xkb_use_extension(1, 0).ok()?.reply().ok()?;
        let there = xkb.supported.then(|| Layouts::of(&conn))??;
        (there.count() > 0).then_some(there)
    }

    /// Those of the server at `conn`, which was told that the XKB extension
    /// is used.
    pub fn of(conn: &RustConnection) -> Option<Layouts> {
        let keyboard = ID::USE_CORE_KBD.into();
        let parts = MapPart::KEY_TYPES | MapPart::KEY_SYMS | MapPart::MODIFIER_MAP;
        let (none, all) = (MapPart::default(), VMod::default());
        let map = conn
            .xkb_get_map(
                keyboard, parts, none, 0, 0, 0, 0, 0, 0, 0, 0, all, 0, 0, 0, 0, 0, 0,
            )
            .ok()?
            .reply()
            .ok()?;
        let kinds = map.map.types_rtrn?;
        let modifiers = map.map.modmap_rtrn.unwrap_or_default();
        Some(Layouts {
            first: map.first_key_sym,
            keys: map.map.syms_rtrn?.iter().map(caps).collect(),
            kinds: kinds.iter().map(kind).collect(),
            modifiers: modifiers
                .iter()
                .map(|m| (m.keycode, u16::from(m.mods)))
                .collect(),
        })
    }

    /// From the map that servers have without XKB: `per` keysyms for each key
    /// from `first` on, the plain one and the one with Shift at first.
    pub fn plain(first: u8, per: u8, syms: &[u32]) -> Layouts {
        let cap = |syms: &[u32]| Keycap {
            kind: 0,
            syms: syms.iter().copied().take(2).collect(),
        };
        let per = usize::from(per.max(1));
        Layouts {
            first,
            keys: syms.chunks(per).map(|k| vec![cap(k)]).collect(),
            kinds: vec![Kind {
                counts: SHIFT,
                levels: vec![(SHIFT, 1)],
            }],
            modifiers: Vec::new(),
        }
    }

    /// How many layouts there are.
    pub fn count(&self) -> usize {
        self.keys.iter().map(Vec::len).max().unwrap_or(0)
    }

    /// The keys of `layout`, each with its code. One that has fewer layouts
    /// is the same in the others.
    fn on(&self, layout: usize) -> impl Iterator<Item = (u8, &Keycap)> {
        let keys = (self.first..=u8::MAX).zip(&self.keys);
        keys.filter_map(move |(code, caps)| {
            let cap = caps.get(layout.checked_rem(caps.len())?)?;
            Some((code, cap))
        })
    }

    /// The keys that have nothing on them, from the last one.
    pub fn spare(&self) -> impl Iterator<Item = u8> {
        let bare = |caps: &&Vec<Keycap>| caps.iter().all(|c| c.syms.iter().all(|s| *s == 0));
        let keys = (self.first..=u8::MAX).zip(&self.keys).rev();
        keys.filter(move |(_, caps)| bare(caps))
            .map(|(code, _)| code)
    }

    /// The key in `layout` that is the modifier `sym`, and which one that is
    /// (`usual`, if the server does not say).
    fn modifier(&self, layout: usize, sym: u32, usual: u16) -> Option<(u8, u16)> {
        let is = |cap: &Keycap| cap.syms.first() == Some(&sym);
        let keys = || {
            self.on(layout)
                .filter(|(_, cap)| is(cap))
                .map(|(code, _)| code)
        };
        let told = |code: u8| self.modifiers.iter().find(|m| m.0 == code).copied();
        keys()
            .find_map(told)
            .or_else(|| keys().next().map(|k| (k, usual)))
    }

    /// What the key `code` types by itself.
    pub fn plainly(&self, code: u8) -> Option<u32> {
        let mut first = self.on(0).filter(|(at, _)| *at == code);
        first.next()?.1.syms.first().copied()
    }

    /// How to type `sym` in `layout` while the modifiers `locked` are on
    /// (Caps Lock), with one of the keys that are `meant`: with as little held
    /// as possible.
    pub fn stroke(
        &self,
        layout: usize,
        sym: u32,
        locked: u16,
        meant: impl Fn(u8) -> bool,
    ) -> Option<Stroke> {
        let shift = self.modifier(layout, keysym::SHIFT_L, SHIFT);
        let altgr = self.modifier(layout, keysym::LEVEL3_SHIFT, MOD5);
        let ways = [
            Some(Vec::new()),
            shift.map(|s| vec![s]),
            altgr.map(|a| vec![a]),
            shift.zip(altgr).map(|(s, a)| vec![s, a]),
        ];
        ways.into_iter().flatten().find_map(|with| {
            let held = with.iter().fold(locked, |all, (_, which)| all | which);
            let types = |cap: &Keycap| {
                let level = self.kinds.get(usize::from(cap.kind))?.level(held);
                cap.syms.get(level).copied()
            };
            let mut keys = self.on(layout).filter(|(code, _)| meant(*code));
            let (keycode, _) = keys.find(|(_, cap)| types(cap) == Some(sym))?;
            Some(Stroke {
                keycode,
                with: with.into_iter().map(|(code, _)| code).collect(),
            })
        })
    }

    /// Does the desktop type one of `syms` in `layout`? It takes the first
    /// place where it finds a keysym, whatever level that is.
    fn types(&self, layout: usize, sym: u32) -> bool {
        let at = |(_, cap): (u8, &Keycap)| cap.syms.iter().position(|s| *s == sym);
        self.on(layout).find_map(at).is_some_and(|l| l < LEVELS)
    }

    /// The first letter of `text` that the desktop has no key for, if no
    /// layout has a key for all of it: only one is in use at a time.
    pub fn lacks(&self, text: &str) -> Option<char> {
        let has = |layout: usize, c: char| keysyms(c).any(|s| self.types(layout, s));
        let lacking = |layout: usize| text.chars().find(|c| !has(layout, *c));
        let first: Vec<char> = (0..self.count()).map_while(lacking).collect();
        if first.len() < self.count() {
            return None;
        }
        // One that none of them has says more.
        let anywhere = |c: char| (0..self.count()).any(|l| has(l, c));
        let nowhere = text.chars().find(|c| !anywhere(*c));
        nowhere.or(first.first().copied())
    }

    /// The key for a shortcut with `c`, where some layout does not have that
    /// letter: the one that has it in another. A person presses that one, too.
    /// The desktop finds a key by its letter only in the layout in use.
    pub fn shortcut(&self, c: char) -> Option<u8> {
        let has = |l: usize| keysyms(c).find(|s| self.types(l, *s));
        if (0..self.count()).all(|l| has(l).is_some()) {
            return None;
        }
        let key = |l: usize| self.stroke(l, has(l)?, 0, |_| true);
        let mut keys = (0..self.count()).filter_map(key);
        keys.find(|k| k.with.is_empty()).map(|k| k.keycode)
    }

    /// The keysym with which the desktop types `c`.
    pub fn keysym(&self, c: char) -> u32 {
        let there = |s: &u32| (0..self.count()).any(|l| self.types(l, *s));
        keysyms(c).find(there).unwrap_or_else(|| char_keysym(c))
    }
}

fn caps(key: &KeySymMap) -> Vec<Keycap> {
    let layouts = usize::from(key.group_info & 0x0f);
    let on = |layout: usize| Keycap {
        kind: key.kt_index.get(layout).copied().unwrap_or(0),
        syms: {
            let width = usize::from(key.width);
            let from = key.syms.iter().skip(layout * width);
            from.take(width).copied().collect()
        },
    };
    (0..layouts).map(on).collect()
}

fn kind(of: &KeyType) -> Kind {
    let active = of.map.iter().filter(|e| e.active);
    Kind {
        counts: u16::from(of.mods_mask),
        levels: active.map(|e| (u16::from(e.mods_mask), e.level)).collect(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::x11fake::{CAPS_LOCK, FakeX, State};

    /// The code of the first key in these tests.
    const FIRST: u8 = 10;

    fn of(state: State) -> Layouts {
        let (_server, conn) = FakeX::start(state);
        let xkb = conn.xkb_use_extension(1, 0).unwrap().reply().unwrap();
        assert!(xkb.supported);
        Layouts::of(&conn).unwrap()
    }

    /// Keys with one layout, or with more, and what each has from level to
    /// level (`⇧` and `⇮` are Shift and AltGr).
    pub fn layouts(keys: &[&[&str]]) -> Layouts {
        let mut state = State::default();
        for (code, key) in (FIRST..).zip(keys) {
            state.map_letters(code, key);
        }
        of(state)
    }

    /// One that has each of `letters` by its number in Unicode.
    pub fn by_number(letters: &str) -> Layouts {
        let mut state = State::default();
        for (code, c) in (FIRST..).zip(letters.chars()) {
            state.map_key(code, [char_keysym(c), 0]);
        }
        of(state)
    }

    #[test]
    fn a_letter_is_known_by_its_old_name_too() {
        let of = |c| keysyms(c).collect::<Vec<u32>>();
        assert_eq!(of('a'), [0x61]);
        assert_eq!(of(' '), [0x20]);
        assert_eq!(of('é'), [0xe9]);
        assert_eq!(of('\n'), [0xff0d]);
        assert_eq!(of('€'), [0x0100_20ac, 0x20ac]);
        assert_eq!(of('ą'), [0x0100_0105, 0x01b1]);
        assert_eq!(of('Œ'), [0x0100_0152, 0x13bc]);
        assert_eq!(of('а'), [0x0100_0430, 0x06c1]);
        assert_eq!(of('Ω'), [0x0100_03a9, 0x07d9]);
        assert_eq!(of('“'), [0x0100_201c, 0x0ad2]);
        assert_eq!(of('…'), [0x0100_2026, 0x0aae]);
        assert_eq!(of('ש'), [0x0100_05e9, 0x0cf9]);
        assert_eq!(of('ا'), [0x0100_0627, 0x05c7]);
        assert_eq!(of('日'), [0x0100_65e5]);
    }

    #[test]
    fn a_letter_without_a_key_is_told() {
        let us = layouts(&[&["aA"], &["eE"], &["nN"], &["1!"], &[" "], &["\n"]]);
        assert_eq!(us.lacks("Anna 1!\n"), None);
        assert_eq!(us.lacks("Anné €"), Some('é'));
        assert_eq!(us.lacks(""), None);
        assert_eq!(us.keysym('A'), 0x41);
        // As before: some other desktop may find it.
        assert_eq!(us.keysym('€'), 0x0100_20ac);

        // AltGr is pressed for it, and with Shift it would be a plain “a”.
        let polish = layouts(&[&["aAąĄ"], &["eE€"]]);
        assert_eq!(polish.lacks("aAą€"), None);
        assert_eq!(polish.lacks("aĄ"), Some('Ą'));
        assert_eq!(polish.keysym('ą'), 0x01b1);
        assert_eq!(polish.keysym('€'), 0x20ac);
    }

    #[test]
    fn a_text_has_to_be_in_one_layout() {
        let both = layouts(&[&["fF", "аА"], &["dD", "вВ"], &["1!"]]);
        assert_eq!(both.lacks("fD1"), None);
        assert_eq!(both.lacks("Ва1!"), None);
        assert_eq!(both.lacks("d в"), Some(' '));
        assert_eq!(both.lacks("dв"), Some('в'));
        assert_eq!(both.keysym('в'), 0x06d7);
    }

    #[test]
    fn a_shortcut_has_a_key_where_some_layout_lacks_the_letter() {
        let both = layouts(&[&["⇧"], &["cC", "сС"], &["[{", "хХ"], &["=+", "=+"]]);
        let key = |c| both.shortcut(c).map(|k| k - FIRST);
        assert_eq!([key('c'), key('[')], [Some(1), Some(2)]);
        // Both have these; this one needs Shift; none has the last.
        assert_eq!(
            ["=", "+", "{", "ñ"].map(|s| key(s.parse().unwrap())),
            [None; 4]
        );
        let latin = layouts(&[&["aA", "qQ"], &["qQ", "aA"]]);
        assert_eq!(latin.shortcut('a'), None);
    }

    /// `letters` as they are typed: the key, and `⇧` or `⇮` for each that is
    /// held with it.
    fn strokes(on: &Layouts, layout: usize, letters: &str, locked: u16) -> String {
        let (shift, altgr) = (FIRST, FIRST + 1);
        let one = |c: char| {
            let there = keysyms(c).find_map(|s| on.stroke(layout, s, locked, |_| true));
            let Some(stroke) = there else {
                return "–".to_string();
            };
            let with = stroke.with.iter().map(|k| match *k {
                k if k == shift => '⇧',
                k if k == altgr => '⇮',
                k => panic!("{k} is held"),
            });
            with.chain(char::from_digit(u32::from(stroke.keycode - FIRST), 36))
                .collect()
        };
        letters.chars().map(one).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_letter_is_typed_with_its_key_and_what_the_layout_wants_held() {
        let german = layouts(&[&["⇧"], &["⇮"], &["qQ@Ω"], &["eE€€"], &["7/{÷"], &["\n"]]);
        assert_eq!(
            strokes(&german, 0, "qQ@Ωe€7/{\n", 0),
            "2 ⇧2 ⇮2 ⇧⇮2 3 ⇮3 4 ⇧4 ⇮4 5"
        );
        assert_eq!(strokes(&german, 0, "ñ", 0), "–");
        // Caps Lock is as Shift, but for digits and signs.
        assert_eq!(strokes(&german, 0, "qQ@7/{", CAPS_LOCK), "⇧2 2 ⇮2 4 ⇧4 ⇮4");
        // Not with any key but these.
        let q = keysyms('q').next().unwrap();
        assert_eq!(german.stroke(0, q, 0, |code| code != FIRST + 2), None);
        assert_eq!(german.plainly(FIRST + 2), Some(q));
        assert_eq!(german.plainly(200), None);
        // Without AltGr there is no way to these.
        let without = layouts(&[&["⇧"], &["·"], &["qQ@Ω"]]);
        assert_eq!(strokes(&without, 0, "Q@", 0), "⇧2 –");
    }

    #[test]
    fn each_layout_has_its_own_letters_and_shares_the_other_keys() {
        let both = layouts(&[&["⇧"], &["⇮"], &["fF", "аА"], &["1!"], &["\n"]]);
        assert_eq!(both.count(), 2);
        assert_eq!(strokes(&both, 0, "fFа1!\n", 0), "2 ⇧2 – 3 ⇧3 4");
        assert_eq!(strokes(&both, 1, "fаА1!\n", 0), "– 2 ⇧2 3 ⇧3 4");
    }

    #[test]
    fn the_old_kind_of_map_has_the_plain_and_the_shifted_one() {
        let shift = keysym::SHIFT_L;
        let on = Layouts::plain(FIRST, 3, &[shift, 0, 0, 0, 0, 0, 0x61, 0x41, 0xe6]);
        assert_eq!(on.count(), 1);
        assert_eq!(strokes(&on, 0, "aAæ", 0), "2 ⇧2 –");
        assert_eq!(on.spare().collect::<Vec<_>>(), [FIRST + 1]);
    }

    #[test]
    fn keys_with_nothing_on_them_can_be_lent() {
        let on = layouts(&[&["aA"], &["·"], &["bB"]]);
        let spare: Vec<u8> = on.spare().collect();
        assert_eq!(spare.first(), Some(&255));
        assert!(!spare.contains(&FIRST) && !spare.contains(&(FIRST + 2)));
        assert!(spare.contains(&(FIRST + 1)) && spare.contains(&8));
    }
}
