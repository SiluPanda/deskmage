//! AT-SPI events as deskmage's notifications.
//!
//! Toolkits send an event only once someone has registered for it with
//! the registry (`RegisterEvent`), so these lists are both what deskmage
//! asks for and what it listens to.

use std::collections::HashMap;

use deskmage_core::events::AxNotification;
use zbus::{OwnedObjectPath, OwnedVariant};

/// Event classes registered: everything that changes what a snapshot
/// would show, or where focus is.
pub const REGISTERED: &[&str] = &[
    "object:state-changed",
    "object:children-changed",
    "object:property-change",
    "object:text-changed",
    "object:bounds-changed",
    "object:selection-changed",
    "object:active-descendant-changed",
    "object:text-caret-moved",
    "object:text-selection-changed",
    "object:visible-data-changed",
    "object:row-inserted",
    "object:row-deleted",
    "window:",
    "focus:",
];

/// The signal interfaces those events arrive on.
pub const INTERFACES: &[&str] = &[
    "org.a11y.atspi.Event.Object",
    "org.a11y.atspi.Event.Window",
    "org.a11y.atspi.Event.Focus",
];

/// What an event (its signal interface, member, detail and first number)
/// means to deskmage. `None`: nothing a snapshot would show changed.
pub fn notification(
    iface: &str,
    member: &str,
    detail: &str,
    detail1: i32,
) -> Option<AxNotification> {
    let on = detail1 != 0;
    let n = match (iface.rsplit('.').next().unwrap_or(""), member) {
        ("Object", "StateChanged") => match detail {
            "focused" if on => AxNotification::FocusedElementChanged,
            "focused" => return None,
            "active" if on => AxNotification::FocusedWindowChanged,
            "active" => return None,
            "defunct" if on => AxNotification::ElementDestroyed,
            "showing" | "visible" | "iconified" | "expanded" | "collapsed" => {
                AxNotification::LayoutChanged
            }
            "checked" | "pressed" | "selected" | "indeterminate" | "enabled" | "sensitive"
            | "editable" | "read-only" | "invalid-entry" | "busy" => AxNotification::ValueChanged,
            other => AxNotification::Other(format!("state-changed:{other}")),
        },
        ("Object", "PropertyChange") => match detail {
            "accessible-name" => AxNotification::TitleChanged,
            "accessible-value" => AxNotification::ValueChanged,
            "accessible-description" | "accessible-help-text" => return None,
            _ => AxNotification::LayoutChanged,
        },
        ("Object", "ChildrenChanged") if detail.starts_with("add") => AxNotification::Created,
        ("Object", "ChildrenChanged") => AxNotification::ElementDestroyed,
        ("Object", "TextChanged") => AxNotification::ValueChanged,
        ("Object", "BoundsChanged") => AxNotification::LayoutChanged,
        ("Object", "VisibleDataChanged" | "ModelChanged") => AxNotification::LayoutChanged,
        ("Object", "SelectionChanged") => AxNotification::SelectedChildrenChanged,
        ("Object", "ActiveDescendantChanged") => AxNotification::FocusedElementChanged,
        ("Object", "TextCaretMoved" | "TextSelectionChanged") => {
            AxNotification::SelectedTextChanged
        }
        ("Object", "RowInserted" | "RowDeleted" | "RowReordered") => {
            AxNotification::RowCountChanged
        }
        ("Window", "Create") => AxNotification::WindowCreated,
        ("Window", "Destroy" | "Close") => AxNotification::ElementDestroyed,
        ("Window", "Activate" | "Raise") => AxNotification::FocusedWindowChanged,
        ("Window", "Deactivate" | "Lower") => return None,
        ("Window", "Move") => AxNotification::WindowMoved,
        ("Window", "Resize" | "Maximize" | "Restore") => AxNotification::WindowResized,
        ("Window", "Minimize") => AxNotification::WindowMiniaturized,
        ("Window", "PropertyChange") if detail == "accessible-name" => AxNotification::TitleChanged,
        ("Focus", "Focus") => AxNotification::FocusedElementChanged,
        (kind, member) => AxNotification::Other(format!("{kind}:{member}:{detail}")),
    };
    Some(n)
}

/// Whether the event says this object now has keyboard focus.
pub fn gains_focus(member: &str, detail: &str, detail1: i32) -> bool {
    (member == "StateChanged" && detail == "focused" && detail1 != 0) || member == "Focus"
}

/// Whether the event says this object is on the screen now.
pub fn appears(member: &str, detail: &str, detail1: i32) -> bool {
    member == "StateChanged" && detail == "showing" && detail1 != 0
}

/// An event's detail string and first number. The body is
/// `(siiva{sv})`; AT-SPI before 2.? sent the app as `(so)` last instead.
pub fn detail(body: &zbus::message::Body) -> (String, i32) {
    if let Ok((d, d1, _, _, _)) = body.deserialize::<(
        String,
        i32,
        i32,
        OwnedVariant,
        HashMap<String, OwnedVariant>,
    )>() {
        return (d, d1);
    }
    if let Ok((d, d1, _, _, _)) =
        body.deserialize::<(String, i32, i32, OwnedVariant, (String, OwnedObjectPath))>()
    {
        return (d, d1);
    }
    (String::new(), 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OBJECT: &str = "org.a11y.atspi.Event.Object";
    const WINDOW: &str = "org.a11y.atspi.Event.Window";

    #[test]
    fn focus_value_and_structure_map_to_deskmages_notifications() {
        use AxNotification::*;
        let cases = [
            (
                OBJECT,
                "StateChanged",
                "focused",
                1,
                Some(FocusedElementChanged),
            ),
            (OBJECT, "StateChanged", "focused", 0, None),
            (OBJECT, "StateChanged", "checked", 1, Some(ValueChanged)),
            (OBJECT, "StateChanged", "showing", 0, Some(LayoutChanged)),
            (OBJECT, "StateChanged", "defunct", 1, Some(ElementDestroyed)),
            (
                OBJECT,
                "PropertyChange",
                "accessible-name",
                0,
                Some(TitleChanged),
            ),
            (
                OBJECT,
                "PropertyChange",
                "accessible-value",
                0,
                Some(ValueChanged),
            ),
            (OBJECT, "PropertyChange", "accessible-description", 0, None),
            (OBJECT, "ChildrenChanged", "add/system", 3, Some(Created)),
            (
                OBJECT,
                "ChildrenChanged",
                "remove",
                3,
                Some(ElementDestroyed),
            ),
            (OBJECT, "TextChanged", "insert", 0, Some(ValueChanged)),
            (OBJECT, "TextCaretMoved", "", 4, Some(SelectedTextChanged)),
            (OBJECT, "BoundsChanged", "", 0, Some(LayoutChanged)),
            (WINDOW, "Create", "", 0, Some(WindowCreated)),
            (WINDOW, "Activate", "", 0, Some(FocusedWindowChanged)),
            (WINDOW, "Minimize", "", 0, Some(WindowMiniaturized)),
            (WINDOW, "Deactivate", "", 0, None),
            (
                "org.a11y.atspi.Event.Focus",
                "Focus",
                "",
                0,
                Some(FocusedElementChanged),
            ),
        ];
        for (iface, member, detail, d1, want) in cases {
            assert_eq!(
                notification(iface, member, detail, d1),
                want,
                "{member} {detail} {d1}"
            );
        }
        // Unknown events are passed on as such (they invalidate widely).
        assert!(matches!(
            notification(OBJECT, "Announcement", "", 0),
            Some(AxNotification::Other(_))
        ));
    }

    #[test]
    fn only_a_gained_focus_moves_the_focus() {
        assert!(gains_focus("StateChanged", "focused", 1));
        assert!(!gains_focus("StateChanged", "focused", 0));
        assert!(!gains_focus("StateChanged", "checked", 1));
        assert!(gains_focus("Focus", "", 0));
    }

    #[test]
    fn every_registered_class_arrives_on_a_listened_interface() {
        for class in REGISTERED {
            let kind = class.split(':').next().unwrap();
            let want = format!(
                "org.a11y.atspi.Event.{}{}",
                kind[..1].to_uppercase(),
                &kind[1..]
            );
            assert!(INTERFACES.contains(&want.as_str()), "{class}");
        }
    }
}
