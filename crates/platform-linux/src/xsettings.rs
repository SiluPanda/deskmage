//! What the desktop tells its X programs about how it should look
//! (XSETTINGS: GNOME, KDE, Xfce, Cinnamon and MATE all do, to programs on
//! XWayland too). Only one of them matters here: whether the user wants
//! animations.

use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

use crate::capture::atom;

/// Does the user want animations? (They do, if the desktop says nothing.)
pub fn animations(conn: &RustConnection, screen: usize) -> bool {
    let ask = || {
        let owner = atom(conn, &format!("_XSETTINGS_S{screen}")).ok()?;
        let owner = conn.get_selection_owner(owner).ok()?.reply().ok()?.owner;
        if owner == x11rb::NONE {
            return None;
        }
        let all = atom(conn, "_XSETTINGS_SETTINGS").ok()?;
        let all = conn.get_property(false, owner, all, AtomEnum::ANY, 0, 65536);
        number(&all.ok()?.reply().ok()?.value, "Gtk/EnableAnimations")
    };
    ask() != Some(0)
}

/// The whole number `name` is set to in `all`, the property's bytes.
fn number(all: &[u8], name: &str) -> Option<u32> {
    let msb = *all.first()? == 1;
    let short = |b: &[u8]| -> Option<usize> {
        let b: [u8; 2] = b.try_into().ok()?;
        Some(usize::from(if msb {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        }))
    };
    let long = |b: &[u8]| -> Option<u32> {
        let b: [u8; 4] = b.try_into().ok()?;
        Some(if msb {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    };
    let padded = |n: usize| n.checked_next_multiple_of(4);
    let count = long(all.get(8..12)?)?;
    let mut rest = all.get(12..)?;
    for _ in 0..count {
        let kind = *rest.first()?;
        let named = short(rest.get(2..4)?)?;
        let this = rest.get(4..4 + named)?;
        // The name, and when it last changed.
        rest = rest.get(4 + padded(named)? + 4..)?;
        let size = match kind {
            0 => 4,
            1 => 4 + padded(long(rest.get(..4)?)? as usize)?,
            2 => 8,
            _ => return None,
        };
        if kind == 0 && this == name.as_bytes() {
            return long(rest.get(..4)?);
        }
        rest = rest.get(size..)?;
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A desktop's settings, with animations on or off, in this machine's
    /// byte order or the other one.
    pub(crate) fn settings(animations: u32, msb: bool) -> Vec<u8> {
        let long = |v: u32| {
            if msb {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let short = |v: u16| {
            if msb {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let mut out = vec![u8::from(msb), 0, 0, 0];
        out.extend(long(7));
        out.extend(long(4));
        let mut add = |kind: u8, name: &str, value: &[u8]| {
            out.extend([kind, 0]);
            out.extend(short(name.len() as u16));
            out.extend(name.as_bytes());
            out.resize(out.len().next_multiple_of(4), 0);
            out.extend(long(3));
            out.extend(value);
            out.resize(out.len().next_multiple_of(4), 0);
        };
        add(0, "Xft/DPI", &long(98304));
        add(1, "Net/ThemeName", &[&long(7)[..], b"Adwaita"].concat());
        add(2, "Net/Colour", &[0; 8]);
        add(0, "Gtk/EnableAnimations", &long(animations));
        out
    }

    #[test]
    fn a_setting_is_found_among_the_others_in_either_byte_order() {
        for msb in [false, true] {
            for on in [0, 1] {
                let all = settings(on, msb);
                assert_eq!(number(&all, "Gtk/EnableAnimations"), Some(on));
                assert_eq!(number(&all, "Xft/DPI"), Some(98304));
                assert_eq!(number(&all, "Net/ThemeName"), None);
                assert_eq!(number(&all, "Gtk/Nothing"), None);
                // Cut short anywhere, it is only not found.
                for n in 0..all.len() - 1 {
                    assert_eq!(number(&all[..n], "Gtk/EnableAnimations"), None);
                }
            }
        }
        // A length no property has.
        let mut odd = settings(1, false);
        odd[24 + 4 + 16..][..4].copy_from_slice(&u32::MAX.to_le_bytes());
        number(&odd, "Gtk/EnableAnimations");
    }
}
