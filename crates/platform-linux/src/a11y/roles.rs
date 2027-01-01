//! AT-SPI2 roles and states, as numbers on the wire, mapped to deskmage's.
//!
//! The numbers are `AtspiRole` and `AtspiStateType` from at-spi2-core
//! (`atspi-constants.h`). A state set travels as `au`: two 32-bit words, the
//! low word first, state *n* being bit *n* of the 64-bit whole.

use deskmage_core::snapshot::Role;

/// AT-SPI role numbers this backend names. (The rest map by number to
/// [`Role::Other`].)
pub mod role {
    pub const ALERT: u32 = 2;
    pub const CANVAS: u32 = 6;
    pub const CHECK_BOX: u32 = 7;
    pub const CHECK_MENU_ITEM: u32 = 8;
    pub const COLOR_CHOOSER: u32 = 9;
    pub const COLUMN_HEADER: u32 = 10;
    pub const COMBO_BOX: u32 = 11;
    pub const DATE_EDITOR: u32 = 12;
    pub const DIAL: u32 = 15;
    pub const DIALOG: u32 = 16;
    pub const DIRECTORY_PANE: u32 = 17;
    pub const FILE_CHOOSER: u32 = 19;
    pub const FILLER: u32 = 20;
    pub const FONT_CHOOSER: u32 = 22;
    pub const FRAME: u32 = 23;
    pub const GLASS_PANE: u32 = 24;
    pub const HTML_CONTAINER: u32 = 25;
    pub const ICON: u32 = 26;
    pub const IMAGE: u32 = 27;
    pub const INTERNAL_FRAME: u32 = 28;
    pub const LABEL: u32 = 29;
    pub const LAYERED_PANE: u32 = 30;
    pub const LIST: u32 = 31;
    pub const LIST_ITEM: u32 = 32;
    pub const MENU: u32 = 33;
    pub const MENU_BAR: u32 = 34;
    pub const MENU_ITEM: u32 = 35;
    pub const OPTION_PANE: u32 = 36;
    pub const PAGE_TAB: u32 = 37;
    pub const PAGE_TAB_LIST: u32 = 38;
    pub const PANEL: u32 = 39;
    pub const PASSWORD_TEXT: u32 = 40;
    pub const POPUP_MENU: u32 = 41;
    pub const PROGRESS_BAR: u32 = 42;
    pub const BUTTON: u32 = 43;
    pub const RADIO_BUTTON: u32 = 44;
    pub const RADIO_MENU_ITEM: u32 = 45;
    pub const ROOT_PANE: u32 = 46;
    pub const ROW_HEADER: u32 = 47;
    pub const SCROLL_BAR: u32 = 48;
    pub const SCROLL_PANE: u32 = 49;
    pub const SEPARATOR: u32 = 50;
    pub const SLIDER: u32 = 51;
    pub const SPIN_BUTTON: u32 = 52;
    pub const SPLIT_PANE: u32 = 53;
    pub const STATUS_BAR: u32 = 54;
    pub const TABLE: u32 = 55;
    pub const TABLE_CELL: u32 = 56;
    pub const TABLE_COLUMN_HEADER: u32 = 57;
    pub const TABLE_ROW_HEADER: u32 = 58;
    pub const TEAROFF_MENU_ITEM: u32 = 59;
    pub const TERMINAL: u32 = 60;
    pub const TEXT: u32 = 61;
    pub const TOGGLE_BUTTON: u32 = 62;
    pub const TOOL_BAR: u32 = 63;
    pub const TOOL_TIP: u32 = 64;
    pub const TREE: u32 = 65;
    pub const TREE_TABLE: u32 = 66;
    pub const VIEWPORT: u32 = 68;
    pub const WINDOW: u32 = 69;
    pub const PARAGRAPH: u32 = 73;
    pub const APPLICATION: u32 = 75;
    pub const AUTOCOMPLETE: u32 = 76;
    pub const ENTRY: u32 = 79;
    pub const CAPTION: u32 = 81;
    pub const DOCUMENT_FRAME: u32 = 82;
    pub const HEADING: u32 = 83;
    pub const SECTION: u32 = 85;
    pub const FORM: u32 = 87;
    pub const LINK: u32 = 88;
    pub const TABLE_ROW: u32 = 90;
    pub const TREE_ITEM: u32 = 91;
    pub const DOCUMENT_SPREADSHEET: u32 = 92;
    pub const DOCUMENT_PRESENTATION: u32 = 93;
    pub const DOCUMENT_TEXT: u32 = 94;
    pub const DOCUMENT_WEB: u32 = 95;
    pub const DOCUMENT_EMAIL: u32 = 96;
    pub const LIST_BOX: u32 = 98;
    pub const GROUPING: u32 = 99;
    pub const NOTIFICATION: u32 = 101;
    pub const LEVEL_BAR: u32 = 103;
    pub const TITLE_BAR: u32 = 104;
    pub const BLOCK_QUOTE: u32 = 105;
    pub const DEFINITION: u32 = 108;
    pub const ARTICLE: u32 = 109;
    pub const LANDMARK: u32 = 110;
    pub const LOG: u32 = 111;
    pub const TIMER: u32 = 115;
    pub const STATIC: u32 = 116;
    pub const SUBSCRIPT: u32 = 119;
    pub const SUPERSCRIPT: u32 = 120;
    pub const DESCRIPTION_TERM: u32 = 122;
    pub const DESCRIPTION_VALUE: u32 = 123;
    pub const FOOTNOTE: u32 = 124;
    pub const CONTENT_DELETION: u32 = 125;
    pub const CONTENT_INSERTION: u32 = 126;
    pub const MARK: u32 = 127;
    pub const PUSH_BUTTON_MENU: u32 = 129;
}

/// AT-SPI state bits this backend reads.
pub mod state {
    pub const ACTIVE: u32 = 1;
    pub const CHECKED: u32 = 4;
    pub const DEFUNCT: u32 = 6;
    pub const EDITABLE: u32 = 7;
    pub const ENABLED: u32 = 8;
    pub const EXPANDED: u32 = 10;
    pub const FOCUSABLE: u32 = 11;
    pub const FOCUSED: u32 = 12;
    pub const ICONIFIED: u32 = 15;
    pub const MODAL: u32 = 16;
    pub const MULTI_LINE: u32 = 17;
    pub const PRESSED: u32 = 20;
    pub const SELECTED: u32 = 23;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const SINGLE_LINE: u32 = 26;
    pub const VISIBLE: u32 = 30;
    /// A bar that does not know how far it is.
    pub const INDETERMINATE: u32 = 32;
    pub const IS_DEFAULT: u32 = 39;
    pub const READ_ONLY: u32 = 43;
}

/// An object's state set, from the two words `GetState` returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct States(pub u64);

impl States {
    /// From `GetState`'s `au` (low word first). Fewer words are zeros;
    /// more are ignored.
    pub fn from_words(words: &[u32]) -> States {
        let low = u64::from(words.first().copied().unwrap_or(0));
        let high = u64::from(words.get(1).copied().unwrap_or(0));
        States(low | (high << 32))
    }

    /// The `au` form of this set.
    pub fn to_words(self) -> [u32; 2] {
        [self.0 as u32, (self.0 >> 32) as u32]
    }

    pub fn of(bits: &[u32]) -> States {
        States(bits.iter().fold(0, |s, b| s | (1u64 << b)))
    }

    pub fn has(self, bit: u32) -> bool {
        bit < 64 && self.0 & (1 << bit) != 0
    }

    /// These, and `bit`.
    pub fn with(self, bit: u32) -> States {
        States(self.0 | (1 << bit))
    }

    /// Usable: neither greyed out (toolkits drop ENABLED, SENSITIVE or
    /// both for that) nor gone.
    pub fn enabled(self) -> bool {
        (self.has(state::ENABLED) || self.has(state::SENSITIVE)) && !self.has(state::DEFUNCT)
    }

    /// On screen now: mapped (VISIBLE) and drawn (SHOWING).
    pub fn on_screen(self) -> bool {
        self.has(state::SHOWING) && self.has(state::VISIBLE)
    }

    pub fn focused(self) -> bool {
        self.has(state::FOCUSED)
    }

    /// The one that is selected, of several in a list, say.
    pub fn selected(self) -> bool {
        self.has(state::SELECTED)
    }
}

/// deskmage's role for an AT-SPI role and state set.
pub fn role_of(atspi: u32, states: States) -> Role {
    use role::*;
    match atspi {
        APPLICATION => Role::Application,
        // GTK 4's dialogs are windows that say they are modal.
        FRAME | WINDOW if states.has(state::MODAL) => Role::Dialog,
        FRAME | WINDOW => Role::Window,
        DIALOG | ALERT | FILE_CHOOSER | COLOR_CHOOSER | FONT_CHOOSER => Role::Dialog,
        BUTTON | TOGGLE_BUTTON => Role::Button,
        PUSH_BUTTON_MENU => Role::MenuButton,
        CHECK_BOX => Role::CheckBox,
        RADIO_BUTTON => Role::RadioButton,
        PASSWORD_TEXT => Role::SecureTextField,
        ENTRY | SPIN_BUTTON => Role::TextField,
        // A text object is a field or an area by its line state.
        TEXT | TERMINAL => {
            if states.has(state::MULTI_LINE) || atspi == TERMINAL {
                Role::TextArea
            } else {
                Role::TextField
            }
        }
        COMBO_BOX | AUTOCOMPLETE => Role::ComboBox,
        // GTK's menu-bar titles ("File") are MENU: each opens its menu.
        MENU => Role::MenuButton,
        MENU_ITEM | CHECK_MENU_ITEM | RADIO_MENU_ITEM | TEAROFF_MENU_ITEM => Role::MenuItem,
        LINK => Role::Link,
        LABEL | PARAGRAPH | STATIC | CAPTION => Role::StaticText,
        HEADING => Role::Heading,
        IMAGE | ICON => Role::Image,
        PANEL | FILLER | ROOT_PANE | LAYERED_PANE | GLASS_PANE | SPLIT_PANE | INTERNAL_FRAME
        | DIRECTORY_PANE | OPTION_PANE | HTML_CONTAINER | CANVAS => Role::Group,
        part if is_part_of_a_page(part) => Role::Group,
        LIST | LIST_BOX | TREE => Role::List,
        LIST_ITEM | TREE_ITEM | TABLE_ROW => Role::Row,
        TABLE_CELL | COLUMN_HEADER | ROW_HEADER | TABLE_COLUMN_HEADER | TABLE_ROW_HEADER => {
            Role::Cell
        }
        TABLE | TREE_TABLE => Role::Table,
        PAGE_TAB => Role::Tab,
        PAGE_TAB_LIST => Role::TabGroup,
        SLIDER | DIAL => Role::Slider,
        SCROLL_PANE | VIEWPORT => Role::ScrollArea,
        TOOL_BAR => Role::Toolbar,
        DOCUMENT_WEB | DOCUMENT_FRAME => Role::WebArea,
        DOCUMENT_TEXT | DOCUMENT_SPREADSHEET | DOCUMENT_PRESENTATION | DOCUMENT_EMAIL => {
            Role::Other("document".into())
        }
        DATE_EDITOR => Role::Other("date_field".into()),
        MENU_BAR => Role::Other("menu_bar".into()),
        POPUP_MENU => Role::Other("menu".into()),
        SCROLL_BAR => Role::Other("scroll_bar".into()),
        PROGRESS_BAR | LEVEL_BAR => Role::Other("progress_bar".into()),
        STATUS_BAR => Role::Other("status_bar".into()),
        TOOL_TIP => Role::Other("tooltip".into()),
        SEPARATOR => Role::Other("separator".into()),
        TITLE_BAR => Role::Other("title_bar".into()),
        NOTIFICATION => Role::Other("notification".into()),
        other => Role::Other(format!("atspi_role_{other}")),
    }
}

/// A field whose contents must never be read, typed into by a model, or
/// shown in a screenshot: AT-SPI's password text (GTK, Qt, Firefox and
/// Chromium all report `<input type=password>` and their own password
/// entries with it).
pub fn is_secure(atspi: u32) -> bool {
    atspi == role::PASSWORD_TEXT
}

/// A part of a page that only holds others, or words that stand out in a
/// sentence.
pub fn is_part_of_a_page(atspi: u32) -> bool {
    use role::*;
    matches!(
        atspi,
        GROUPING
            | SECTION
            | FORM
            | ARTICLE
            | LANDMARK
            | BLOCK_QUOTE
            | DEFINITION
            | LOG
            | TIMER
            | DESCRIPTION_TERM
            | DESCRIPTION_VALUE
            | FOOTNOTE
    ) || runs_in_text(atspi)
}

/// Words that stand out in a sentence, but for a link.
pub fn runs_in_text(atspi: u32) -> bool {
    use role::*;
    matches!(
        atspi,
        SUBSCRIPT | SUPERSCRIPT | CONTENT_DELETION | CONTENT_INSERTION | MARK
    )
}

/// Whether a role is a window-level container (the roots of an app's
/// windows).
pub fn is_window(atspi: u32) -> bool {
    matches!(
        atspi,
        role::FRAME | role::WINDOW | role::DIALOG | role::ALERT | role::FILE_CHOOSER
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_role_numbers_are_at_spis() {
        // Spot checks against atspi-constants.h, across the whole range.
        assert_eq!(role::CHECK_BOX, 7);
        assert_eq!(role::FRAME, 23);
        assert_eq!(role::PASSWORD_TEXT, 40);
        assert_eq!(role::BUTTON, 43);
        assert_eq!(role::TEXT, 61);
        assert_eq!(role::WINDOW, 69);
        assert_eq!(role::APPLICATION, 75);
        assert_eq!(role::ENTRY, 79);
        assert_eq!(role::LINK, 88);
        assert_eq!(role::DOCUMENT_WEB, 95);
        assert_eq!(role::PUSH_BUTTON_MENU, 129);
        assert_eq!(state::FOCUSED, 12);
        assert_eq!(state::SHOWING, 25);
        assert_eq!(state::VISIBLE, 30);
        assert_eq!(state::READ_ONLY, 43);
    }

    #[test]
    fn a_state_set_is_two_words_low_first() {
        // FOCUSED (12) in the low word, READ_ONLY (43) in the high word.
        let s = States::from_words(&[1 << 12, 1 << (43 - 32)]);
        assert!(s.has(state::FOCUSED) && s.has(state::READ_ONLY));
        assert!(!s.has(state::ENABLED));
        assert_eq!(s.to_words(), [1 << 12, 1 << 11]);
        assert_eq!(States::of(&[state::FOCUSED, state::READ_ONLY]), s);
        // Short or long arrays from odd toolkits do not panic.
        assert_eq!(States::from_words(&[]), States(0));
        assert!(States::from_words(&[1 << 25, 0, 7]).has(state::SHOWING));
        assert!(!s.has(64) && !s.has(200));
    }

    #[test]
    fn enabled_visible_and_focused_follow_the_toolkits() {
        let on = States::of(&[
            state::ENABLED,
            state::SENSITIVE,
            state::SHOWING,
            state::VISIBLE,
        ]);
        assert!(on.enabled() && on.on_screen() && !on.focused());
        // Greyed out: GTK drops both; some toolkits drop only one.
        assert!(!States::of(&[state::SHOWING]).enabled());
        assert!(States::of(&[state::SENSITIVE]).enabled());
        assert!(!States::of(&[state::ENABLED, state::DEFUNCT]).enabled());
        // Mapped but scrolled away, or drawn but unmapped: not on screen.
        assert!(!States::of(&[state::VISIBLE]).on_screen());
        assert!(!States::of(&[state::SHOWING]).on_screen());
    }

    #[test]
    fn roles_map_to_deskmages() {
        let none = States::default();
        let cases = [
            (role::BUTTON, Role::Button),
            (role::TOGGLE_BUTTON, Role::Button),
            (role::PUSH_BUTTON_MENU, Role::MenuButton),
            (role::CHECK_BOX, Role::CheckBox),
            (role::RADIO_BUTTON, Role::RadioButton),
            (role::ENTRY, Role::TextField),
            (role::PASSWORD_TEXT, Role::SecureTextField),
            (role::COMBO_BOX, Role::ComboBox),
            (role::MENU, Role::MenuButton),
            (role::MENU_ITEM, Role::MenuItem),
            (role::CHECK_MENU_ITEM, Role::MenuItem),
            (role::LINK, Role::Link),
            (role::LABEL, Role::StaticText),
            (role::HEADING, Role::Heading),
            (role::IMAGE, Role::Image),
            (role::PANEL, Role::Group),
            (role::LIST_BOX, Role::List),
            (role::LIST_ITEM, Role::Row),
            (role::TABLE_CELL, Role::Cell),
            (role::TABLE, Role::Table),
            (role::PAGE_TAB, Role::Tab),
            (role::PAGE_TAB_LIST, Role::TabGroup),
            (role::SLIDER, Role::Slider),
            (role::SCROLL_PANE, Role::ScrollArea),
            (role::TOOL_BAR, Role::Toolbar),
            (role::DOCUMENT_WEB, Role::WebArea),
            (role::FRAME, Role::Window),
            (role::DIALOG, Role::Dialog),
            (role::APPLICATION, Role::Application),
        ];
        for (n, want) in cases {
            assert_eq!(role_of(n, none), want, "role {n}");
        }
        assert_eq!(
            role_of(role::SEPARATOR, none),
            Role::Other("separator".into())
        );
        assert_eq!(role_of(250, none), Role::Other("atspi_role_250".into()));
    }

    #[test]
    fn a_text_object_is_a_field_or_an_area_by_its_lines() {
        let single = States::of(&[state::SINGLE_LINE, state::EDITABLE]);
        let multi = States::of(&[state::MULTI_LINE, state::EDITABLE]);
        assert_eq!(role_of(role::TEXT, single), Role::TextField);
        assert_eq!(role_of(role::TEXT, multi), Role::TextArea);
        assert_eq!(role_of(role::TERMINAL, single), Role::TextArea);
    }

    #[test]
    fn only_password_text_is_secure_and_the_firewall_sees_it() {
        assert!(is_secure(role::PASSWORD_TEXT));
        for n in [role::ENTRY, role::TEXT, role::LABEL, role::COMBO_BOX] {
            assert!(!is_secure(n), "{n}");
        }
        assert!(role_of(role::PASSWORD_TEXT, States::default()).is_text_input());
    }
}
