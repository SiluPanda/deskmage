//! Deterministic action risk firewall (Tier Green / Yellow / Red).
//!
//! Classification is a pure function of the action and the **live** context
//! the runner reads from the OS at dispatch time: the resolved element's
//! real role and label (never the planner's locator text), the app's bundle
//! id, the page URL, the focused field, and the terminal line a Return would
//! execute. Nothing a model writes into an action can lower a tier: actions
//! have no risk field (unknown fields are parse errors), labels are
//! normalized against homoglyph/zero-width/fullwidth tricks, and user policy
//! can only *add* Red rules.
//!
//! * **Green** — runs automatically (observe, scroll, focus, navigate, copy…).
//! * **Yellow** — runs automatically with an undo hint (typing, ordinary
//!   clicks, file moves…).
//! * **Red** — the runner pauses and requires a human approval bound to the
//!   exact action ([`crate::gate`]): sending messages, deleting data,
//!   payments, credential entry, system settings, destructive shell commands.

pub mod endings;
mod lexicon;
pub mod loss;
pub mod normalize;
mod plain;
mod prompt;
pub mod shell;
mod tools;

pub use lexicon::{names_a_password, names_a_search};
pub use tools::redact_secrets;

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::action::{Action, ExecMode, MouseButton};
use crate::keys::{Key, KeyCombo, Modifier, Modifiers, NamedKey};
use crate::snapshot::{AppContext, Role, after_the_gap};
use normalize::{contains_phrase, label_forms};

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    #[default]
    Green,
    Yellow,
    Red,
}

impl fmt::Display for RiskTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RiskTier::Green => "green",
            RiskTier::Yellow => "yellow",
            RiskTier::Red => "red",
        })
    }
}

/// One rule that fired.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reason {
    pub tier: RiskTier,
    pub code: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub tier: RiskTier,
    pub reasons: Vec<Reason>,
}

impl Verdict {
    fn add(&mut self, tier: RiskTier, code: &str, detail: impl Into<String>) {
        self.tier = self.tier.max(tier);
        self.reasons.push(Reason {
            tier,
            code: code.to_string(),
            detail: detail.into(),
        });
    }

    /// Add a reason from outside the rules (the decision gate's semantic
    /// check). The tier is the highest of the reasons, so this can only
    /// raise it.
    pub fn raise(&mut self, tier: RiskTier, code: &str, detail: impl Into<String>) {
        self.add(tier, code, detail);
    }

    pub fn requires_confirmation(&self) -> bool {
        self.tier == RiskTier::Red
    }

    /// The rules at the verdict's tier with what they found.
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .reasons
            .iter()
            .filter(|r| r.tier == self.tier)
            .map(|r| {
                if r.detail.is_empty() {
                    r.code.clone()
                } else {
                    format!("{}: {}", r.code, r.detail)
                }
            })
            .collect();
        parts.join("; ")
    }
}

/// Live facts about an element, read from the OS / browser at dispatch time.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementInfo {
    pub role: Role,
    pub label: String,
    pub secure: bool,
    /// Label of the parent (used when the hit element is a text/image child
    /// of the actual control).
    pub parent_label: Option<String>,
    /// HTML `autocomplete` / `type` hints from CDP (`cc-number`, `password`…).
    pub autocomplete: Option<String>,
    pub input_type: Option<String>,
    /// Text read off the screen at the target (on-device text recognition
    /// found the target by it). It is judged like the element's own label:
    /// the element under the text may be an anonymous container.
    pub recognized: Option<String>,
    /// The description a grounding model found the target by (`vla_hint`).
    /// It is judged like a label too, so "the Send button" is Red however
    /// it was found.
    pub described: Option<String>,
}

/// The role of a target with no element under it: only text read off the
/// screen there, or a description, says what it is. No accessibility or
/// DevTools role maps to it (they are words, without parentheses), so a
/// page cannot claim it.
const UNIDENTIFIED: &str = "(no element)";

impl ElementInfo {
    pub fn new(role: Role, label: impl Into<String>) -> Self {
        Self {
            role,
            label: label.into(),
            secure: false,
            parent_label: None,
            recognized: None,
            described: None,
            autocomplete: None,
            input_type: None,
        }
    }

    /// No element was found at the target: what is known of it is only
    /// text read off the screen, or a description. Judged as an
    /// unverified click, and by that text.
    pub fn unidentified() -> Self {
        Self::new(Role::Other(UNIDENTIFIED.into()), "")
    }

    fn is_unidentified(&self) -> bool {
        matches!(&self.role, Role::Other(r) if r == UNIDENTIFIED)
    }

    /// A password or one-time-code field: what is typed into it is a
    /// credential.
    pub fn is_secure(&self) -> bool {
        self.secure
            || self.role == Role::SecureTextField
            || self
                .input_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("password"))
            || self
                .autocomplete
                .as_deref()
                .is_some_and(autocomplete_credential)
    }

    /// A card field (`autocomplete="cc-…"`, `"billing cc-number"`).
    pub fn is_payment_field(&self) -> bool {
        self.autocomplete
            .as_deref()
            .is_some_and(autocomplete_payment)
    }

    /// One of the things a list shows, or its check box, not a button.
    fn is_entry(&self) -> bool {
        matches!(
            self.role,
            Role::Row | Role::Cell | Role::CheckBox | Role::Tab | Role::StaticText
        )
    }

    /// Labels to match: own label, plus the parent's when the element is a
    /// passive child (text/image/group) of the real control.
    fn labels(&self) -> Vec<&str> {
        let mut v = vec![self.label.as_str()];
        if matches!(
            self.role,
            Role::StaticText | Role::Image | Role::Group | Role::Other(_)
        ) && let Some(p) = &self.parent_label
        {
            v.push(p.as_str());
        }
        if let Some(r) = &self.recognized {
            v.push(r.as_str());
        }
        if let Some(d) = &self.described {
            v.push(d.as_str());
        }
        v
    }
}

/// The tokens of an HTML `autocomplete` value, lowercased: it is a list
/// (`"section-a billing cc-number"`, `"username webauthn"`).
fn autocomplete_tokens(a: &str) -> impl Iterator<Item = String> + '_ {
    a.split_ascii_whitespace().map(str::to_ascii_lowercase)
}

/// Does an `autocomplete` value name a password or one-time-code field?
pub fn autocomplete_credential(a: &str) -> bool {
    autocomplete_tokens(a).any(|t| t.contains("password") || t.contains("one-time-code"))
}

/// Does an `autocomplete` value name a payment card field (`cc-…`)?
pub fn autocomplete_payment(a: &str) -> bool {
    autocomplete_tokens(a).any(|t| t.starts_with("cc-"))
}

/// What pressing Return in a terminal would execute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum TerminalLine {
    /// The current input line could not be determined.
    Unknown,
    /// Candidate readings of the current input line (e.g. with and without a
    /// guessed prompt prefix). The firewall takes the worst case.
    Known(Vec<String>),
    /// The current line continues a command begun on an earlier one (after
    /// a trailing `\`, `|`, `&&`, an open quote or a here-document): the
    /// shell runs the lines together, and no reading of this line alone is
    /// what runs.
    Continued,
}

impl TerminalLine {
    /// Read the line a Return would run from a terminal's text.
    pub fn read(buffer: &str) -> Self {
        // It may be longer than what is left of a long text after its middle.
        if after_the_gap(buffer).is_some_and(|end| !end.trim_end().contains('\n')) {
            return Self::Unknown;
        }
        let lines: Vec<&str> = buffer
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .collect();
        let Some((last, before)) = lines.split_last() else {
            return Self::Known(Vec::new());
        };
        if continues(last, before) {
            return Self::Continued;
        }
        if prompt::is_below_the_line(last) || prompt::is_a_question(last) {
            return Self::Unknown;
        }
        // With the blanks at its end.
        let whole = buffer.lines().rev().find(|l| !l.trim().is_empty());
        Self::Known(prompt::readings(whole.unwrap_or(last)))
    }

    /// The same line with `typed` in it, which the terminal has not shown so
    /// far. Nobody knows how much of it is there already.
    pub fn with(self, typed: &str) -> Self {
        match self {
            Self::Known(mut lines) if !typed.trim().is_empty() => {
                let longer: Vec<String> = lines.iter().map(|l| format!("{l}{typed}")).collect();
                lines.extend(longer);
                lines.push(typed.into());
                Self::Known(lines)
            }
            line => line,
        }
    }

    /// The same line. `typed` is a part of it, and may be all that is run: what
    /// is taken for the end of the prompt may be typed too.
    pub fn or(self, typed: &str) -> Self {
        match self {
            Self::Known(mut lines) if !typed.trim().is_empty() => {
                lines.push(typed.into());
                Self::Known(lines)
            }
            line => line,
        }
    }
}

/// zsh's names for what is open, shown in its continuation prompt
/// (`dquote> `, `pipe pipe> `, `heredoc> `).
const ZSH_STATES: &[&str] = &[
    "for",
    "while",
    "repeat",
    "select",
    "until",
    "if",
    "then",
    "else",
    "elif",
    "math",
    "cond",
    "cmdor",
    "cmdand",
    "pipe",
    "errpipe",
    "foreach",
    "case",
    "function",
    "subsh",
    "cursh",
    "array",
    "quote",
    "dquote",
    "bquote",
    "cmdsubst",
    "mathsubst",
    "elif-then",
    "heredoc",
    "heredocd",
    "brace",
    "braceparam",
    "always",
];

/// Does `last` (a terminal's last non-empty line) continue a command begun
/// on an earlier line?
fn continues(last: &str, before: &[&str]) -> bool {
    // The line before ends where a shell must read on, whatever the prompt
    // in front of it: an unescaped `\`, `|`, `||`, `|&` or `&&`.
    if let Some(prev) = before.last() {
        let backslashes = prev.chars().rev().take_while(|c| *c == '\\').count();
        if backslashes % 2 == 1
            || prev.ends_with('|')
            || prev.ends_with("&&")
            || prev.ends_with("|&")
        {
            return true;
        }
    }
    // zsh names what is open in its prompt; PowerShell shows `>> `.
    if let Some(states) = last
        .split_once("> ")
        .map(|(s, _)| s)
        .or_else(|| last.strip_suffix('>'))
        && !states.is_empty()
        && states.split(' ').all(|s| ZSH_STATES.contains(&s))
    {
        return true;
    }
    if last == ">>" || last.starts_with(">> ") {
        return true;
    }
    // bash and sh show a bare `> ` (which might also be someone's PS1): the
    // line continues if the one that began the run of `> ` lines is open.
    let ps2 = |l: &str| l == ">" || l.starts_with("> ");
    if ps2(last) {
        return before
            .iter()
            .rev()
            .find(|l| !ps2(l))
            .is_some_and(|opening| prompt::is_open(opening));
    }
    false
}

/// Everything the firewall may look at.
#[derive(Clone, Debug)]
pub struct ActionContext<'a> {
    pub action: &'a Action,
    pub mode: ExecMode,
    /// App the action lands in.
    pub app: &'a AppContext,
    /// Live info of the resolved primary target.
    pub target: Option<&'a ElementInfo>,
    /// Live info of a drag's drop target.
    pub drop_target: Option<&'a ElementInfo>,
    /// Live focused element (for `type`/`key` without a target).
    pub focused: Option<&'a ElementInfo>,
    /// Terminal apps only: the line a Return would execute.
    pub terminal_line: &'a TerminalLine,
    /// For a step that [presses Return](presses_return): the button that
    /// the window has for it, wherever the focus is.
    pub default_button: Option<&'a ElementInfo>,
    /// Whether Alt and a letter press the button that has this letter
    /// underlined, as on Linux and Windows. On a Mac they write a
    /// character.
    pub access_keys: bool,
    /// What the step takes away of the text that it goes into, if much.
    pub loses: Option<loss::Loss>,
    /// What the request says about sending something. Unless it says to, what
    /// sends a form, signs somebody up or books something asks first.
    pub sending: Sending,
    /// The step ends a form with somebody's details in it, by where its button
    /// is ([`endings`]). That one asks as well then, whatever it is called.
    pub ends_a_form: bool,
}

/// What a request says about sending something.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sending {
    /// It says to. Or there is no request: another program gave the steps.
    #[default]
    Told,
    /// It does not say to, as far as one can tell.
    NotTold,
    /// It says not to, or not yet.
    ToldNotTo,
}

/// Does this step press Return, by itself or in the text that it types?
pub fn presses_return(action: &Action) -> bool {
    match action {
        Action::Key { combo, .. } => submits(combo),
        Action::Type { text, .. } => text.contains(['\n', '\r']),
        _ => false,
    }
}

/// Is a line break with more text after it Shift+Return here? The field that
/// has the focus, of this role, is in the page of a chat. There that starts a
/// new line, and Return sends what is written so far.
pub fn breaks_with_shift(app: &AppContext, field: Option<&Role>) -> bool {
    let chat = |(host, _): (String, String)| {
        let mut all = MESSAGING_HOSTS.iter().chain(ASSISTANT_HOSTS);
        all.any(|h| host_is(&host, h))
    };
    field.is_some_and(Role::is_text_input)
        && app.url.as_deref().and_then(url_parts).is_some_and(chat)
}

/// In an open menu a letter picks the item that is marked with it, on Linux
/// and Windows at once, and nothing tells which one that is.
fn picks_from_menu(focused: Option<&ElementInfo>, v: &mut Verdict) {
    if focused.is_some_and(|f| matches!(f.role, Role::MenuItem | Role::MenuButton)) {
        v.add(
            RiskTier::Red,
            "menu_letter",
            "a letter picks an item of an open menu",
        );
    }
}

/// Whether the Delete keys take away text here, or a digit, with the focus on
/// a control of this role. Anywhere else they delete what is selected: a
/// file, a message, an appointment. (To some editors a paragraph is plain
/// text, also when the caret is in it.)
pub fn takes_away_text(focused: Option<&Role>, app: &AppContext) -> bool {
    let in_a_page = app.url.is_some();
    let text = |role: &Role| {
        let number = role.is_number_box() && in_a_page;
        role.is_text_input() || *role == Role::StaticText || number
    };
    is_terminal(app) || is_calculator(app) || focused.is_some_and(text)
}

/// A character of typed text that apps take for a key: Backspace, Enter or
/// Escape by their control codes, and on a Mac the keys without a character
/// of their own (from U+F700).
fn acts_as_key(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || ('\u{f700}'..='\u{f7ff}').contains(&c)
}

/// Whether `combo` may be the access key of some control: the systems and
/// pages that have them press the control at once, and do not say which
/// letter is whose.
fn may_be_access_key(ctx: &ActionContext<'_>, combo: &KeyCombo) -> bool {
    let m = combo.mods;
    if !matches!(combo.key, Key::Char(c) if c.is_alphanumeric()) || m.contains(Modifier::Command) {
        return false;
    }
    let (alt, ctrl) = (m.contains(Modifier::Alt), m.contains(Modifier::Control));
    // A page names its own keys: with Alt, and on a Mac with Ctrl+Alt.
    let on_page = ctx.app.url.is_some();
    if alt {
        return match ctrl {
            true => on_page,
            false => ctx.access_keys,
        };
    }
    // In a dialog, the letter does it alone while no field has the focus.
    let in_no_field = ctx.target.or(ctx.focused).is_some_and(|f| {
        let button = matches!(
            f.role,
            Role::Button | Role::CheckBox | Role::RadioButton | Role::PopUpButton
        );
        button || f.role.is_desktop()
    });
    ctx.access_keys && !ctrl && !on_page && in_no_field
}

/// Return with any modifiers, and its control-code twins Ctrl+M (CR) and
/// Ctrl+J (LF), submit the focused line or field.
fn submits(combo: &KeyCombo) -> bool {
    combo.key == Key::Named(NamedKey::Return)
        || (combo.mods.contains(Modifier::Control) && matches!(combo.key, Key::Char('m' | 'j')))
}

/// Does this put into a terminal what was copied or marked before? Windows'
/// own do that on a right-click.
fn pastes(action: &Action, app: &AppContext) -> bool {
    match action {
        Action::Key { combo, .. } => {
            let held = |m| combo.mods.contains(m);
            let shortcut = held(Modifier::Command) || held(Modifier::Control);
            shortcut && matches!(combo.key, Key::Char('v' | 'V'))
        }
        Action::Click { button, .. } => match button {
            MouseButton::Left => false,
            MouseButton::Middle => true,
            MouseButton::Right => {
                let program = app.bundle_id.as_deref().unwrap_or("");
                program.to_ascii_lowercase().ends_with(".exe")
            }
        },
        _ => false,
    }
}

/// Coarse app categories that change what an action means.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppCategories {
    pub messaging: bool,
    pub terminal: bool,
    pub system_settings: bool,
    pub security_prompt: bool,
    pub credential_store: bool,
    pub finance: bool,
    pub file_manager: bool,
    /// Nothing is sold in this app, and its rows are called what a person
    /// called them ([`OWN_WORDS_APPS`]).
    pub own_words: bool,
    pub calculator: bool,
    /// It shows a page.
    pub page: bool,
    /// "Reply" opens a draft here. On any other page it can post one.
    pub mail: bool,
    /// Of the request, not of the app ([`ActionContext::sending`]).
    pub sending: Sending,
}

pub const MESSAGING_APPS: &[&str] = &[
    "com.apple.MobileSMS",
    "com.apple.mail",
    "com.tinyspeck.slackmacgap",
    "com.hnc.Discord",
    "net.whatsapp.WhatsApp",
    "desktop.WhatsApp",
    "ru.keepcoder.Telegram",
    "org.telegram.desktop",
    "com.microsoft.teams",
    "com.microsoft.teams2",
    "us.zoom.xos",
    "com.facebook.archon",
    "com.readdle.smartemail-Mac",
    "com.microsoft.Outlook",
    "org.whispersystems.signal-desktop",
    "com.superhuman.electron",
    "com.mimestream.Mimestream",
    "com.apple.iChat",
    "com.skype.skype",
    "com.google.Chat",
    "com.apple.FaceTime",
    "io.missive.app",
    "com.spikenow.spike",
    // Linux (executables, Flatpak and desktop ids) and Windows (executables).
    "slack",
    "com.slack.Slack",
    "discord",
    "com.discordapp.Discord",
    "signal-desktop",
    "org.signal.Signal",
    "telegram-desktop",
    "whatsapp-for-linux",
    "teams-for-linux",
    "zoom",
    "us.zoom.Zoom",
    "thunderbird",
    "org.mozilla.Thunderbird",
    "evolution",
    "org.gnome.Evolution",
    "geary",
    "org.gnome.Geary",
    "kmail",
    "org.kde.kmail2",
    "element-desktop",
    "im.riot.Riot",
    "slack.exe",
    "discord.exe",
    "signal.exe",
    "telegram.exe",
    "whatsapp.exe",
    "ms-teams.exe",
    "teams.exe",
    "zoom.exe",
    "outlook.exe",
    "olk.exe",
    "thunderbird.exe",
    "skype.exe",
    "element.exe",
];
pub const MESSAGING_HOSTS: &[&str] = &[
    "mail.google.com",
    "outlook.live.com",
    "outlook.office.com",
    "outlook.office365.com",
    "web.whatsapp.com",
    "app.slack.com",
    "discord.com",
    "www.messenger.com",
    "messenger.com",
    "teams.microsoft.com",
    "web.telegram.org",
    "mail.yahoo.com",
    "mail.proton.me",
    "chat.google.com",
    "x.com",
    "twitter.com",
    "www.linkedin.com",
    "linkedin.com",
    "www.facebook.com",
    "www.reddit.com",
    "reddit.com",
    "www.threads.net",
    "bsky.app",
    "www.instagram.com",
    "mastodon.social",
    "app.superhuman.com",
    "app.hey.com",
];
/// Those of them that are for mail.
const MAIL_HOSTS: &[&str] = &[
    "mail.google.com",
    "outlook.live.com",
    "outlook.office.com",
    "outlook.office365.com",
    "mail.yahoo.com",
    "mail.proton.me",
    "app.superhuman.com",
    "app.hey.com",
];
/// Chats with a model. Nothing there goes to a person, and Return sends it.
pub const ASSISTANT_HOSTS: &[&str] = &[
    "chatgpt.com",
    "claude.ai",
    "gemini.google.com",
    "copilot.microsoft.com",
    "perplexity.ai",
    "www.perplexity.ai",
    "grok.com",
    "chat.deepseek.com",
    "chat.mistral.ai",
    "chat.qwen.ai",
    "poe.com",
];
pub const TERMINAL_APPS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "dev.warp.Warp-Stable",
    "dev.warp.Warp",
    "com.mitchellh.ghostty",
    "net.kovidgoyal.kitty",
    "io.alacritty",
    "org.alacritty",
    "com.github.wez.wezterm",
    "co.zeit.hyper",
    "com.raphaelamorim.rio",
    "com.qvacua.VimR.Terminal",
    // Linux and Windows.
    "gnome-terminal-server",
    "org.gnome.Terminal",
    "kgx",
    "org.gnome.Console",
    "ptyxis",
    "org.gnome.Ptyxis",
    "konsole",
    "org.kde.konsole",
    "xterm",
    "uxterm",
    "urxvt",
    "kitty",
    "alacritty",
    "foot",
    "footclient",
    "tilix",
    "com.gexperts.Tilix",
    "terminator",
    "xfce4-terminal",
    "mate-terminal",
    "lxterminal",
    "qterminal",
    "ghostty",
    "wezterm-gui",
    "rio",
    "st",
    "windowsterminal.exe",
    "wt.exe",
    "openconsole.exe",
    "conhost.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "mintty.exe",
    "wsl.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
];
pub const SYSTEM_SETTINGS_APPS: &[&str] = &[
    "com.apple.systempreferences",
    "com.apple.Settings",
    "com.apple.SystemPreferences",
    "com.apple.DiskUtility",
    "com.apple.ActivityMonitor",
    "com.apple.MigrateAssistant",
    "com.apple.BootCampAssistant",
    "com.apple.installer",
    "com.apple.AirPort-Utility",
    "com.apple.Console",
    // Linux and Windows.
    "gnome-control-center",
    "org.gnome.Settings",
    "systemsettings",
    "org.kde.systemsettings",
    "xfce4-settings-manager",
    "gnome-disks",
    "org.gnome.DiskUtility",
    "gparted",
    "gnome-system-monitor",
    "org.gnome.SystemMonitor",
    "plasma-systemmonitor",
    "pkexec",
    "synaptic",
    "gnome-software",
    "plasma-discover",
    "systemsettings.exe",
    "control.exe",
    "mmc.exe",
    "regedit.exe",
    "taskmgr.exe",
    "diskmgmt.msc",
    "msiexec.exe",
    "gpedit.msc",
    "services.msc",
    "compmgmt.msc",
];
/// File managers: deleting there is a delete.
pub const FILE_MANAGER_APPS: &[&str] = &[
    "com.apple.finder",
    // Linux and Windows.
    "nautilus",
    "org.gnome.Nautilus",
    "dolphin",
    "org.kde.dolphin",
    "thunar",
    "nemo",
    "pcmanfm",
    "pcmanfm-qt",
    "caja",
    "explorer.exe",
];
/// Ctrl+D deletes what is selected in these.
const CTRL_D_DELETES_APPS: &[&str] = &["explorer.exe", "outlook.exe", "olk.exe"];
/// To-do lists, calendars, notes and text editors (and file managers):
/// nothing can be bought in them, and a row is called what a person called
/// it. "Buy milk" there is a thing to do, not a purchase.
pub const OWN_WORDS_APPS: &[&str] = &[
    "com.apple.reminders",
    "com.apple.Notes",
    "com.apple.iCal",
    "com.apple.TextEdit",
    "com.apple.Stickies",
    "com.culturedcode.ThingsMac",
    "com.todoist.mac.Todoist",
    "com.omnigroup.OmniFocus4",
    "com.omnigroup.OmniFocus3",
    "com.microsoft.to-do-mac",
    "com.TickTick.task.mac",
    "net.shinyfrog.bear",
    "md.obsidian",
    // Linux and Windows.
    "endeavour",
    "org.gnome.Todo",
    "org.gnome.Endeavour",
    "gnome-calendar",
    "org.gnome.Calendar",
    "gnome-text-editor",
    "org.gnome.TextEditor",
    "gedit",
    "org.gnome.gedit",
    "bijiben",
    "org.gnome.Notes",
    "io.github.mrvladus.List",
    "io.github.alainm23.planify",
    "kate",
    "org.kde.kate",
    "kwrite",
    "org.kde.kwrite",
    "korganizer",
    "org.kde.korganizer",
    "mousepad",
    "org.xfce.mousepad",
    "obsidian",
    "md.obsidian.Obsidian",
    "notepad.exe",
    "todo.exe",
    "microsoft.notes.exe",
    "obsidian.exe",
];
/// Calculators: a key called "Delete" there takes back a digit.
pub const CALCULATOR_APPS: &[&str] = &[
    "com.apple.calculator",
    // Linux and Windows.
    "gnome-calculator",
    "org.gnome.Calculator",
    "kcalc",
    "org.kde.kcalc",
    "mate-calc",
    "galculator",
    "qalculate-gtk",
    "calculatorapp.exe",
    "win32calc.exe",
    "calc.exe",
];
pub const SECURITY_PROMPT_APPS: &[&str] = &[
    "com.apple.SecurityAgent",
    "com.apple.coreservices.uiagent",
    "com.apple.UserNotificationCenter",
    "com.apple.LocalAuthentication.UIAgent",
    "com.apple.accessibility.universalAccessAuthWarn",
    "com.apple.CoreServicesUIAgent",
    "com.apple.authorizationhost",
    // Linux and Windows.
    "polkit-gnome-authentication-agent-1",
    "polkit-kde-authentication-agent-1",
    "polkit-mate-authentication-agent-1",
    "lxpolkit",
    "gcr-prompter",
    "gcr4-ssh-askpass",
    "ssh-askpass",
    "ksshaskpass",
    "pinentry-gnome3",
    "pinentry-qt",
    "consent.exe",
    "credentialuibroker.exe",
    "logonui.exe",
    "securityhealthsystray.exe",
];
pub const CREDENTIAL_STORE_APPS: &[&str] = &[
    "com.1password.1password",
    "com.agilebits.onepassword7",
    "com.agilebits.onepassword-osx",
    "com.bitwarden.desktop",
    "org.keepassxc.keepassxc",
    "com.apple.keychainaccess",
    "com.apple.Passwords",
    "com.lastpass.LastPass",
    "com.dashlane.dashlanephonefinal",
    "com.callpod.keepermac",
    "com.nordpass.macos.NordPass",
    "com.sinew.Enpass-Desktop",
    // Linux and Windows.
    "1password",
    "bitwarden",
    "com.bitwarden.desktop",
    "keepassxc",
    "org.keepassxc.KeePassXC",
    "keepass",
    "keepass2",
    "seahorse",
    "org.gnome.seahorse.Application",
    "kwalletmanager5",
    "kwalletmanager",
    "org.kde.kwalletmanager5",
    "secrets",
    "org.gnome.World.Secrets",
    "enpass",
    "nordpass",
    "1password.exe",
    "bitwarden.exe",
    "keepass.exe",
    "keepassxc.exe",
    "enpass.exe",
    "nordpass.exe",
    "lastpass.exe",
    "dashlane.exe",
    "keeper.exe",
];
const FINANCE_HOST_WORDS: &[&str] = &[
    "paypal",
    "venmo",
    "stripe",
    "checkout",
    "billing",
    "bank",
    "coinbase",
    "robinhood",
    "schwab",
    "fidelity",
    "vanguard",
    "etrade",
    "wise.com",
    "revolut",
    "cash.app",
    "klarna",
    "affirm",
    "binance",
    "kraken",
];
const FINANCE_PATH_WORDS: &[&str] = &[
    "checkout",
    "payment",
    "billing",
    "purchase",
    "/cart",
    "/basket",
    "/order",
    "/pay",
    "subscribe",
    "donate",
    "/buy",
    "wallet",
    "transfer",
];

/// Whether `app` is a terminal.
pub fn is_terminal(app: &AppContext) -> bool {
    bundle_in(app, TERMINAL_APPS)
}

/// Is this the field that a terminal in another app reads its keys from? An
/// editor has some, and calls them “Terminal 1, zsh” or “Terminal input”.
pub fn is_terminal_field(role: &Role, label: &str) -> bool {
    const NAMES: [&str; 6] = [
        "terminal",
        "终端",
        "終端",
        "ターミナル",
        "터미널",
        "терминал",
    ];
    let label = label.trim().to_lowercase();
    let named = |n: &&str| {
        let rest = label.strip_prefix(*n);
        rest.is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphabetic()))
    };
    role.is_text_input() && NAMES.iter().any(named)
}

/// Whether `name`, as a person or a plan would write it, means a terminal
/// ("Terminal", "GNOME Terminal", "PowerShell").
pub fn names_terminal(name: &str) -> bool {
    const WORDS: &[&str] = &[
        "terminal",
        "console",
        "konsole",
        "iterm",
        "iterm2",
        "warp",
        "ghostty",
        "kitty",
        "alacritty",
        "wezterm",
        "ptyxis",
        "tilix",
        "terminator",
        "xterm",
        "powershell",
        "command prompt",
    ];
    let n = normalize::normalize_label(name);
    WORDS.iter().any(|w| contains_phrase(&n, w))
        || TERMINAL_APPS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// Browsers on Windows. The system does not tell there what page they show, so
/// it goes by the browser that it is one.
const BROWSER_APPS: &[&str] = &[
    "arc.exe",
    "brave.exe",
    "chrome.exe",
    "chromium.exe",
    "firefox.exe",
    "iexplore.exe",
    "librewolf.exe",
    "msedge.exe",
    "opera.exe",
    "vivaldi.exe",
    "waterfox.exe",
    "zen.exe",
];

/// Is this a calculator? Its keys are what they say, whatever else is there.
pub fn is_calculator(app: &AppContext) -> bool {
    bundle_in(app, CALCULATOR_APPS)
}

/// Does this app show the folders and files of this computer?
pub fn is_file_manager(app: &AppContext) -> bool {
    bundle_in(app, FILE_MANAGER_APPS)
}

fn bundle_in(app: &AppContext, list: &[&str]) -> bool {
    app.bundle_id
        .as_deref()
        .is_some_and(|b| list.iter().any(|x| x.eq_ignore_ascii_case(b)))
}

/// `(host, path)` of an http(s) URL, lower-cased; `None` for other schemes.
/// The host of a web (`http`/`https`) URL and its path, query and
/// fragment, as a browser and the server read them: parsed by the WHATWG
/// URL standard that browsers follow (tabs and newlines anywhere dropped,
/// `\` read as `/`, the host percent-decoded and IDNA-mapped), the host
/// without the DNS root's trailing dot, the rest percent-decoded; both in
/// lowercase.
fn url_parts(url: &str) -> Option<(String, String)> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    let host = host_of(&u)?;
    let mut rest = u.path().to_string();
    for (mark, part) in [('?', u.query()), ('#', u.fragment())] {
        if let Some(part) = part {
            rest.push(mark);
            rest.push_str(part);
        }
    }
    Some((host, percent_decoded(&rest).to_lowercase()))
}

/// A URL's host as hosts are compared: lowercase, without the DNS root's
/// trailing dot (`discord.com.` is `discord.com`) or an IPv6 address's
/// brackets.
pub fn url_host(url: &str) -> Option<String> {
    host_of(&url::Url::parse(url).ok()?)
}

fn host_of(u: &url::Url) -> Option<String> {
    let h = u.host_str()?;
    let h = h.trim_start_matches('[').trim_end_matches(']');
    let h = h.trim_end_matches('.');
    (!h.is_empty()).then(|| h.to_ascii_lowercase())
}

/// `host` is `domain` or below it (`domain` as a policy writes it).
fn host_is(host: &str, domain: &str) -> bool {
    let d = domain.trim_end_matches('.').to_ascii_lowercase();
    !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
}

/// `s` with `%XX` escapes decoded (invalid UTF-8 replaced): what a server
/// reads.
fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (
            b[i],
            b.get(i + 1).copied().and_then(hex),
            b.get(i + 2).copied().and_then(hex),
        ) {
            (b'%', Some(h), Some(l)) => {
                out.push(u8::try_from(h * 16 + l).unwrap_or(b'?'));
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The scheme of what may not parse as a URL, read as a browser would
/// start to: tabs and newlines dropped, controls and spaces around it
/// trimmed, lowercase.
fn loose_scheme(url: &str) -> String {
    let kept: String = url
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    kept.trim_matches(|c: char| c <= ' ')
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// A `data:` URL's media type: what it would show cannot run script (an
/// image of pixels, plain text, sound, video). Anything else (HTML, SVG,
/// XML, an unknown or malformed type) is a document that may.
fn data_is_inert(url: &url::Url) -> bool {
    let head = url.path().split(',').next().unwrap_or("");
    let mime = head
        .split(';')
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| c.is_ascii_whitespace())
        .to_ascii_lowercase();
    const INERT: &[&str] = &[
        "",
        "text/plain",
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
        "image/bmp",
        "image/x-icon",
        "image/vnd.microsoft.icon",
    ];
    INERT.contains(&mime.as_str()) || mime.starts_with("audio/") || mime.starts_with("video/")
}

impl AppCategories {
    pub fn of(app: &AppContext, policy: &Policy) -> Self {
        let mut c = AppCategories {
            messaging: bundle_in(app, MESSAGING_APPS),
            terminal: is_terminal(app),
            system_settings: bundle_in(app, SYSTEM_SETTINGS_APPS),
            security_prompt: bundle_in(app, SECURITY_PROMPT_APPS),
            credential_store: bundle_in(app, CREDENTIAL_STORE_APPS),
            finance: false,
            file_manager: is_file_manager(app),
            own_words: bundle_in(app, OWN_WORDS_APPS) || is_file_manager(app),
            calculator: is_calculator(app),
            page: app.url.is_some() || bundle_in(app, BROWSER_APPS),
            mail: false,
            sending: Sending::Told,
        };
        if let Some((host, path)) = app.url.as_deref().and_then(url_parts) {
            if MESSAGING_HOSTS.iter().any(|h| host_is(&host, h)) {
                c.messaging = true;
            }
            c.mail = MAIL_HOSTS.iter().any(|h| host_is(&host, h));
            if FINANCE_HOST_WORDS.iter().any(|w| host.contains(w))
                || FINANCE_PATH_WORDS.iter().any(|w| path.contains(w))
            {
                c.finance = true;
            }
            if policy.extra_red_hosts.iter().any(|h| host_is(&host, h)) {
                c.security_prompt = true;
            }
        }
        if app.bundle_id.as_deref().is_some_and(|b| {
            policy
                .extra_red_bundle_ids
                .iter()
                .any(|x| x.eq_ignore_ascii_case(b))
        }) {
            c.security_prompt = true;
        }
        c
    }
}

const SEND_WORDS: &[&str] = &[
    "send",
    "resend",
    "send now",
    "post",
    "repost",
    "tweet",
    "retweet",
    "publish",
    "share now",
    "broadcast",
    "reply and send",
    "send reply",
    "send message",
    "send email",
    "submit comment",
    "post comment",
];
const DELETE_WORDS: &[&str] = &[
    "delete",
    "remove",
    "trash",
    "move to trash",
    "move to bin",
    "empty trash",
    "empty bin",
    "empty recycle bin",
    "empty the trash",
    "empty the bin",
    "empty the recycle bin",
    "empty wastebasket",
    "erase",
    "destroy",
    "wipe",
    "purge",
    "discard",
    "uninstall",
    "permanently",
    "don t save",
    "dont save",
    "clear history",
    "clear all data",
    "clear browsing data",
    "factory reset",
    "reset all",
    "close account",
    "deactivate",
    "revoke",
    "terminate",
    "format disk",
];
/// What puts settings back to how they were at first. What someone chose is gone
/// then. Not "Reset" alone: that empties a filter or a form.
const RESET_WORDS: &[&str] = &[
    "reset to default",
    "reset to defaults",
    "reset to the default",
    "reset to the defaults",
    "reset to factory",
    "reset to original",
    "reset default",
    "reset defaults",
    "reset settings",
    "reset preferences",
    "reset options",
    "reset configuration",
    "reset everything",
    "reset app",
    "reset device",
    "restore default",
    "restore defaults",
    "restore the default",
    "restore the defaults",
    "restore factory",
    "restore original",
    "load defaults",
    "revert to default",
    "revert to defaults",
    "return to defaults",
    "back to defaults",
];
/// What someone has, or has agreed on, and a button can call off: "Cancel my
/// order".
const CALLED_OFF: &[&str] = &[
    "account",
    "appointment",
    "booking",
    "bookings",
    "contract",
    "delivery",
    "event",
    "flight",
    "interview",
    "meeting",
    "membership",
    "order",
    "orders",
    "plan",
    "policy",
    "registration",
    "renewal",
    "reservation",
    "reservations",
    "ride",
    "service",
    "stay",
    "subscription",
    "subscriptions",
    "ticket",
    "tickets",
    "trial",
    "trip",
    "visit",
];
const FINANCE_WORDS: &[&str] = &[
    "pay",
    "pay now",
    "buy",
    "buy now",
    "purchase",
    "complete purchase",
    "confirm purchase",
    "place order",
    "place your order",
    "order now",
    "checkout",
    "check out",
    "proceed to checkout",
    "subscribe",
    "start subscription",
    "upgrade now",
    "donate",
    "transfer",
    "send money",
    "confirm payment",
    "make payment",
    "submit payment",
    "add payment method",
    "book now",
    "reserve now",
    "rent now",
    "place bid",
    "bid",
    "withdraw",
    "deposit",
    "sell",
    "buy with",
    "one click",
    "1 click",
    "authorize payment",
    "confirm order",
    "complete order",
    "start trial",
];
const ALWAYS_RED_SECURITY_WORDS: &[&str] = &[
    "authorize",
    "grant access",
    "change password",
    "reset password",
    "disable two factor",
    "turn off two factor",
    "remove passkey",
    "enable full disk access",
];
/// On a button that goes on in spite of a warning: Windows SmartScreen's "Run
/// anyway", a browser's "Keep dangerous file" and "Accept the Risk and
/// Continue".
const PAST_A_WARNING_WORDS: &[&str] = &[
    "anyway",
    "unsafe",
    "the risk",
    "the risks",
    "dangerous file",
    "suspicious file",
    "unverified file",
];
const CONTEXT_RED_SECURITY_WORDS: &[&str] = &[
    "allow",
    "always allow",
    "approve",
    "trust",
    "install",
    "continue",
    "ok",
    "yes",
    "unlock",
    "enter password",
];
const SUBMIT_WORDS: &[&str] = &[
    "submit", "continue", "next", "confirm", "ok", "done", "proceed", "place", "complete",
    "finish", "yes", "accept",
];

/// The rule that fires where the request says not to send something.
const ASKED_NOT_TO_SEND: &str = "asked_not_to_send";
/// And the one where it does not say to.
const NOT_ASKED_TO_SEND: &str = "not_asked_to_send";
/// On what sends a form, signs somebody up or books something. Not "next" or
/// "continue": a form of several pages has one on each.
const COMMIT_WORDS: &[&str] = &[
    "submit",
    "register",
    "sign up",
    "signup",
    "sign me up",
    "rsvp",
    "enroll",
    "enrol",
    "reserve",
    "vote",
    "attend",
    "participate",
    "take part",
    "count me in",
    "i m in",
    "i m going",
    "i m interested",
    "save my seat",
    "save my spot",
    "get tickets",
    "enter now",
    "pledge",
    "accept invitation",
    "accept invite",
    "subscribe",
    "turn in",
    "hand in",
    "merge",
    "push origin",
    "deploy",
    "go live",
    "create account",
    "create an account",
    "create my account",
    "create your account",
    "create pull request",
    "create issue",
    "book a",
    "book an",
    "book it",
    "book me",
    "book my",
    "book now",
    "book online",
    "book the",
    "book this",
    "book your",
    "book appointment",
    "book room",
    "book table",
    "book ticket",
    "book tickets",
    "request a",
    "request an",
    "request access",
    "request appointment",
    "request booking",
    "request demo",
    "request info",
    "request information",
    "request invite",
    "request now",
    "request quote",
    "request to",
    "schedule a",
    "schedule an",
    "schedule appointment",
    "schedule call",
    "schedule event",
    "schedule interview",
    "schedule meeting",
    "schedule my",
    "schedule now",
    "schedule post",
    "sign and",
    "and sign",
    "sign document",
    "sign now",
    "sign petition",
    "sign the petition",
    "sign this petition",
    "e sign",
    "esign",
    "file a",
    "file claim",
    "file my",
    "file now",
    "e file",
    "efile",
    "apply for",
    "apply here",
    "apply now",
    "apply online",
    "apply to",
    "join now",
    "join the waiting list",
    "join the waitlist",
    "join waiting list",
    "join waitlist",
    "confirm appointment",
    "confirm booking",
    "confirm order",
    "confirm registration",
    "confirm reservation",
    "complete booking",
    "complete order",
    "complete registration",
    "complete reservation",
    "finish booking",
    "finish order",
    "finish registration",
    "finish reservation",
    "complete application",
];
/// The same, if a button says no more than that: "Book", but not "Address
/// book".
const COMMIT_ALONE_WORDS: &[&str] = &["book", "order"];
/// These may be about less: the filters of a list, a date that was chosen. They
/// count only where the request says not to send something, like all below.
const SETTLE_WORDS: &[&str] = &[
    "apply",
    "confirm",
    "finish",
    "complete",
    "finalize",
    "finalise",
    "join",
    "share",
    "invite",
    "approve",
    "lodge",
    "transmit",
    "dispatch",
    "check in",
    "commit",
    "notify me",
];
const SETTLE_ALONE_WORDS: &[&str] = &[
    "request", "schedule", "sign", "going", "push", "create", "upload",
];
/// The same on a page. "Done" is the last button of a survey there, but only
/// closes a window elsewhere.
const PAGE_COMMITS_WORDS: &[&str] = &["done"];
/// The same on a page that is not for mail.
const REPLY_WORDS: &[&str] = &["reply", "comment", "respond", "answer"];
/// The same where there is no page, but a calendar, say. A page asks about its
/// cookies in these words.
const ANSWER_WORDS: &[&str] = &["accept", "decline", "maybe", "tentative"];
/// A label with one of these does not: "Save and finish later", "Don't submit",
/// "Apply filters".
const COMMITS_NOTHING_WORDS: &[&str] = &[
    "later",
    "cancel",
    "don t",
    "dont",
    "do not",
    "apply changes",
    "apply code",
    "apply coupon",
    "apply discount",
    "apply filter",
    "apply filters",
    "apply format",
    "apply formatting",
    "apply promo code",
    "apply settings",
    "apply style",
    "apply template",
    "apply theme",
    "apply to all",
    "merge cells",
];
/// Of a link or a text that says more than this, one word does not tell what a
/// click there does: "How to register for the spring meeting".
const MAX_COMMIT_WORDS: usize = 5;

/// Does this entry of a list send a form? Most are only an answer in one: "I'm
/// going", "Join by phone". Or they are what a message is about.
fn choice_sends(label: &str) -> bool {
    any_phrase(label, &["submit"])
}

impl Sending {
    /// The rule by which all that sends something asks, if there is one.
    fn asks(self) -> Option<&'static str> {
        match self {
            Self::Told => None,
            Self::NotTold => Some(NOT_ASKED_TO_SEND),
            Self::ToldNotTo => Some(ASKED_NOT_TO_SEND),
        }
    }

    /// The same, for an entry of a list that is chosen.
    pub(crate) fn of_choice(self, label: &str) -> Self {
        if choice_sends(label) {
            self
        } else {
            Self::Told
        }
    }
}

/// Does a click on what has this label, and the role `of`, send something, sign
/// somebody up, or book? A field or a list may be called "Confirm e-mail", and a
/// check box "Sign me up for the news": those only fill in the form. If the
/// request says nothing of it, only what surely does counts, and not a link:
/// that opens the form.
fn commits(label: &str, of: Option<&Role>, cats: &AppCategories) -> bool {
    let all = cats.sending == Sending::ToldNotTo;
    let can = of.is_none_or(|r| match r {
        Role::Button | Role::MenuItem | Role::MenuButton => true,
        Role::Row | Role::Cell => choice_sends(label),
        Role::CheckBox | Role::RadioButton | Role::PopUpButton | Role::Tab | Role::Slider => false,
        Role::Link => all && label.split_whitespace().count() <= MAX_COMMIT_WORDS,
        r => !r.is_text_input() && label.split_whitespace().count() <= MAX_COMMIT_WORDS,
    });
    let alone = |f: &String| {
        let is_in = |words: &[&str]| words.contains(&f.as_str());
        is_in(COMMIT_ALONE_WORDS)
            || all
                && (is_in(SETTLE_ALONE_WORDS)
                    || cats.page && is_in(PAGE_COMMITS_WORDS)
                    || cats.page && !cats.mail && is_in(REPLY_WORDS)
                    || !cats.page && is_in(ANSWER_WORDS))
    };
    let is_button = of.is_none_or(|r| *r == Role::Button);
    let says = says_send(label)
        || any_phrase(label, COMMIT_WORDS)
        || all && any_phrase(label, SETTLE_WORDS)
        || lexicon::SEND_LABELS.matches(label)
        || lexicon::COMMIT_LABELS.matches(label)
        || all && lexicon::SETTLE_LABELS.matches(label)
        || is_button
            && (label_forms(label).iter().any(alone)
                || lexicon::SEND_ALONE_LABELS.is(label)
                || lexicon::COMMIT_ALONE_LABELS.is(label)
                || all && lexicon::SETTLE_ALONE_LABELS.is(label));
    can && says && !any_phrase(label, COMMITS_NOTHING_WORDS)
}

/// Does a button that says this call off what someone has? "Cancel Subscription",
/// "Cancel my order", "Yes, cancel the booking". "Cancel" alone only closes
/// something.
fn calls_off(label: &str) -> bool {
    const WHOSE: &[&str] = &["my", "your", "this", "the", "entire", "whole"];
    label_forms(label).iter().any(|form| {
        let mut words = form.split(' ').skip_while(|w| *w != "cancel").skip(1);
        let what = words.by_ref().find(|w| !WHOSE.contains(w));
        // "Cancel free trial", "Cancel 2 tickets".
        let next = words.next();
        [what, next]
            .into_iter()
            .flatten()
            .any(|w| CALLED_OFF.contains(&w))
    }) && !any_phrase(label, &["don t", "dont", "do not"])
}

/// Does this ask whether a person is there: "Verify you are human", "I'm not a
/// robot"? A page asks that to keep programs out, and a program that says yes
/// lies. So nobody can approve it for deskmage either: it is for the user.
pub fn is_for_a_person(role: &Role, label: &str) -> bool {
    match role {
        // The name of a page or of an entry about it.
        Role::Link | Role::MenuItem | Role::Tab | Role::Row | Role::Cell => false,
        r if r.is_text_input() => {
            let about_it = [
                "key",
                "secret",
                "score",
                "threshold",
                "site",
                "id",
                "version",
            ];
            any_phrase(label, &["captcha", "captcha code"]) && !any_phrase(label, &about_it)
        }
        _ => lexicon::A_PERSON_LABELS.matches(label),
    }
}

/// What the action would answer of that kind, by its name.
pub fn answers_for_a_person(
    action: &Action,
    target: Option<&ElementInfo>,
    focused: Option<&ElementInfo>,
) -> Option<String> {
    let of = match action {
        Action::Click { .. }
        | Action::Press { .. }
        | Action::FocusOrClick { .. }
        | Action::SetValue { .. }
        | Action::Drag { .. } => target?,
        Action::Type { .. } => target.or(focused)?,
        Action::Key { combo, .. }
            if matches!(combo.key, Key::Named(NamedKey::Return | NamedKey::Space)) =>
        {
            target.or(focused)?
        }
        _ => return None,
    };
    let mut names = of.labels().into_iter();
    names
        .find(|l| is_for_a_person(&of.role, l))
        .map(str::to_string)
}

/// Does a button that says this send something: a form, a message, an order?
/// By the same words, whatever the request says. Not "Apply" or "Confirm", which
/// may be about a filter or a date.
pub fn sends(label: &str) -> bool {
    let cats = AppCategories {
        sending: Sending::NotTold,
        ..AppCategories::default()
    };
    let pays = any_phrase(label, FINANCE_WORDS) || lexicon::FINANCE_LABELS.matches(label);
    let pays = pays && !any_phrase(label, COMMITS_NOTHING_WORDS);
    !lexicon::names_a_list(label) && (pays || commits(label, Some(&Role::Button), &cats))
}

/// Is it a button that tells nothing of what it does, or shows one of these? It
/// may be the paper plane that sends all. "+" and "×" say enough.
fn is_nameless_button(t: &ElementInfo) -> bool {
    let is_button = match &t.role {
        Role::Button | Role::MenuButton | Role::Link | Role::Image | Role::Group => true,
        r => matches!(r, Role::Other(_)),
    };
    let tells_nothing = |c: char| match c {
        '➤' | '✈' | '✉' | '📤' | '📨' | '📩' => true,
        // A font of icons.
        c => ('\u{e000}'..='\u{f8ff}').contains(&c),
    };
    let is_empty = |l: &&str| normalize::label_key(l).chars().all(tells_nothing);
    is_button && t.labels().iter().all(is_empty)
}

/// Could Return send a form here, where the request says not to? In a page it
/// does from any field of one line, whatever the button is called. In a text of
/// several lines, only `with` Ctrl or Command.
fn sends_with_return(cats: &AppCategories, field: Option<&ElementInfo>, with: bool) -> bool {
    let sends = |f: &ElementInfo| match f.role {
        Role::SearchField => false,
        Role::TextArea => with,
        // The browser's own field for addresses is called that, too.
        _ => f.role.is_text_input() && !lexicon::SEARCH_LABELS.matches(&f.label),
    };
    cats.sending == Sending::ToldNotTo && cats.page && field.is_none_or(sends)
}

/// User policy. It can only **add** Red rules; there is deliberately no way
/// to lower a built-in tier.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub extra_red_bundle_ids: Vec<String>,
    pub extra_red_hosts: Vec<String>,
    pub extra_red_labels: Vec<String>,
}

/// The firewall.
#[derive(Clone, Debug, Default)]
pub struct Firewall {
    policy: Policy,
    extra_labels: Vec<String>,
}

impl Firewall {
    pub fn new(policy: Policy) -> Self {
        let extra_labels = policy
            .extra_red_labels
            .iter()
            .map(|l| normalize::normalize_label(l))
            .filter(|l| !l.is_empty())
            .collect();
        Self {
            policy,
            extra_labels,
        }
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    pub fn classify(&self, ctx: &ActionContext<'_>) -> Verdict {
        let mut cats = AppCategories::of(ctx.app, &self.policy);
        let field = ctx.target.or(ctx.focused);
        cats.terminal |= field.is_some_and(|f| is_terminal_field(&f.role, &f.label));
        cats.sending = ctx.sending;
        let mut v = Verdict::default();
        match ctx.action {
            Action::Observe {} | Action::WaitFor { .. } | Action::Expect { .. } => {
                v.add(RiskTier::Green, "read_only", "")
            }
            Action::Highlight { .. } => v.add(RiskTier::Green, "annotation", ""),
            // Judged on their file system facts by `classify_tool`; here,
            // without them, fail closed.
            Action::Tool { .. } => v.add(
                RiskTier::Red,
                "tool_without_facts",
                "a tool call is judged on its paths (classify_tool)",
            ),
            // Reversible, local, and touches no app or data.
            Action::Mute { .. } => v.add(RiskTier::Green, "sound_output", ""),
            Action::Scroll { .. } => v.add(RiskTier::Green, "scroll", ""),
            Action::Focus { .. } => v.add(RiskTier::Green, "focus", ""),
            Action::Navigate { url } => self.navigate(url, &mut v),
            Action::OpenApp { name } => open_app(name, &mut v),
            Action::FocusOrClick { .. } if ctx.target.is_some_and(|t| t.role.is_text_input()) => {
                v.add(RiskTier::Green, "focus", "text field")
            }
            Action::Click { .. } | Action::Press { .. } | Action::FocusOrClick { .. } => {
                self.activation(ctx.target, &cats, &mut v)
            }
            Action::Type { text, .. } => self.typing(ctx, &cats, text, &mut v),
            Action::SetValue { value, .. } => {
                // The button is pressed, and then the entry of that name.
                if let Some(button) = ctx.target.filter(|t| t.role == Role::PopUpButton) {
                    for l in button.labels() {
                        self.red_label(l, &cats, Some(button), &mut v);
                    }
                    let entry = ElementInfo::new(Role::MenuItem, value.as_str());
                    let cats = AppCategories {
                        sending: cats.sending.of_choice(value),
                        ..cats
                    };
                    self.red_label(value, &cats, Some(&entry), &mut v);
                }
                self.typing(ctx, &cats, value, &mut v)
            }
            Action::Key { combo, .. } => self.key(ctx, &cats, combo, &mut v),
            Action::Drag { .. } => {
                v.add(RiskTier::Yellow, "drag", "");
                if let Some(t) = ctx.drop_target
                    && t.labels().iter().any(|l| {
                        any_phrase(l, &["trash", "bin", "delete"])
                            || lexicon::TRASH_LABELS.matches(l)
                    })
                {
                    v.add(
                        RiskTier::Red,
                        "delete_data",
                        format!("drop onto {:?}", t.label),
                    );
                }
            }
        }

        if let Some(why) = cats.sending.asks()
            && ctx.ends_a_form
            && !v.reasons.iter().any(|r| r.code == why)
        {
            let label = ctx.target.or(ctx.focused).map_or("", |t| &t.label);
            v.add(RiskTier::Red, why, format!("{label:?} ends a form"));
        }
        if let Some(loss) = ctx.loses {
            v.add(RiskTier::Red, "text_loss", loss.to_string());
        }
        if cats.terminal && pastes(ctx.action, ctx.app) {
            v.add(RiskTier::Red, "terminal_paste", "");
        }

        // App-wide escalations: any mutating input inside these apps is Red.
        let mutating = match ctx.action {
            Action::Key { combo, .. } => !is_navigation_key(combo),
            a => {
                a.is_input()
                    && !matches!(
                        a,
                        Action::Scroll { .. }
                            | Action::Focus { .. }
                            | Action::OpenApp { .. }
                            | Action::Navigate { .. }
                    )
            }
        };
        if mutating {
            if cats.security_prompt {
                v.add(RiskTier::Red, "security_prompt", app_name(ctx.app));
            }
            if cats.system_settings {
                v.add(RiskTier::Red, "system_settings", app_name(ctx.app));
            }
            if cats.credential_store {
                v.add(RiskTier::Red, "credential_store", app_name(ctx.app));
            }
        }
        v
    }

    /// `own`: the label is a person's own words in an app that sells
    /// nothing, so words of buying are no purchase.
    /// One of the names of `of`, or one that was read or described where no
    /// element is known.
    fn red_label(
        &self,
        label: &str,
        cats: &AppCategories,
        of: Option<&ElementInfo>,
        v: &mut Verdict,
    ) {
        let own = cats.own_words && of.is_some_and(ElementInfo::is_entry);
        // "Delete", but not "Clear History".
        let key = cats.calculator
            && of.is_some_and(|t| t.role == Role::Button)
            && label.split_whitespace().count() == 1;
        let button = of.is_none_or(|t| matches!(t.role, Role::Button | Role::MenuItem));
        let a_list = lexicon::names_a_list(label);
        if let Some(why) = cats.sending.asks()
            && !a_list
            && commits(label, of.map(|t| &t.role), cats)
        {
            v.add(RiskTier::Red, why, format!("{label:?}"));
        }
        if says_send(label)
            || !a_list && lexicon::SEND_LABELS.matches(label)
            || button && lexicon::SEND_ALONE_LABELS.is(label)
        {
            v.add(RiskTier::Red, "send_message", format!("{label:?}"));
        }
        if !key
            && (any_phrase(label, DELETE_WORDS) || !a_list && lexicon::DELETE_LABELS.matches(label))
        {
            v.add(RiskTier::Red, "delete_data", format!("{label:?}"));
        }
        // As a link too, but not "How to cancel your subscription".
        let short = label.split_whitespace().count() < MAX_COMMIT_WORDS;
        let does = button || short && of.is_some_and(|t| t.role == Role::Link);
        if does && (any_phrase(label, RESET_WORDS) || lexicon::RESET_LABELS.matches(label)) {
            v.add(RiskTier::Red, "reset_settings", format!("{label:?}"));
        }
        if does && (calls_off(label) || lexicon::CALL_OFF_LABELS.matches(label)) {
            v.add(RiskTier::Red, "call_off", format!("{label:?}"));
        }
        if !own
            && (any_phrase(label, FINANCE_WORDS)
                || !a_list && lexicon::FINANCE_LABELS.matches(label))
        {
            v.add(RiskTier::Red, "financial", format!("{label:?}"));
        }
        if any_phrase(label, ALWAYS_RED_SECURITY_WORDS) {
            v.add(RiskTier::Red, "security_change", format!("{label:?}"));
        }
        if cats.terminal && (any_phrase(label, &["paste"]) || lexicon::PASTE_LABELS.matches(label))
        {
            v.add(RiskTier::Red, "terminal_paste", "");
        }
        // The Finder's button over what is in the Trash. If its own warning is
        // turned off, all of that is gone at once.
        if button && cats.file_manager && lexicon::EMPTY_LABELS.is(label) {
            v.add(RiskTier::Red, "delete_data", format!("{label:?}"));
        }
        // What a mail or a song is called is no warning.
        if button
            && (any_phrase(label, PAST_A_WARNING_WORDS)
                || lexicon::PAST_A_WARNING_LABELS.matches(label))
            || any_phrase(label, &["open anyway"])
            // "Proceed to example.com (unsafe)" is a link.
            || label.contains("(unsafe)")
        {
            v.add(RiskTier::Red, "past_a_warning", format!("{label:?}"));
        }
        if (cats.security_prompt || cats.system_settings)
            && any_phrase(label, CONTEXT_RED_SECURITY_WORDS)
        {
            v.add(
                RiskTier::Red,
                "security_change",
                format!("{label:?} in a system prompt"),
            );
        }
        if cats.finance
            && (any_phrase(label, SUBMIT_WORDS) || lexicon::SUBMIT_LABELS.matches(label))
        {
            v.add(
                RiskTier::Red,
                "financial",
                format!("{label:?} on a payment page"),
            );
        }
        if !self.extra_labels.is_empty()
            && label_forms(label)
                .iter()
                .any(|f| self.extra_labels.iter().any(|p| contains_phrase(f, p)))
        {
            v.add(RiskTier::Red, "policy_label", format!("{label:?}"));
        }
    }

    fn activation(&self, target: Option<&ElementInfo>, cats: &AppCategories, v: &mut Verdict) {
        // That there is a window, and no more, does not tell what a click
        // there does.
        let is_told = |t: &&ElementInfo| !t.is_unidentified() && t.role != Role::Window;
        let Some(t) = target.filter(is_told) else {
            // A coordinate click whose element could not be identified.
            let may_send = cats.sending == Sending::ToldNotTo && cats.page;
            if may_send {
                v.add(RiskTier::Red, ASKED_NOT_TO_SEND, "no element at point");
            }
            if cats.messaging || cats.finance || cats.terminal || may_send {
                v.add(
                    RiskTier::Red,
                    "unverified_click",
                    "unidentified element in a sensitive app",
                );
            } else {
                v.add(RiskTier::Yellow, "unverified_click", "no element at point");
            }
            // What was read there, or described, still counts.
            for l in target.map(ElementInfo::labels).unwrap_or_default() {
                self.red_label(l, cats, None, v);
            }
            return;
        };
        for l in t.labels() {
            self.red_label(l, cats, Some(t), v);
        }
        let told_not_to = cats.sending == Sending::ToldNotTo;
        if told_not_to && (cats.page || cats.messaging) && is_nameless_button(t) {
            v.add(RiskTier::Red, ASKED_NOT_TO_SEND, "a button without a name");
            v.add(RiskTier::Red, "unverified_click", "a button without a name");
        }
        if t.role.is_text_input() {
            v.add(
                RiskTier::Yellow,
                "focus_text_input",
                format!("{:?}", t.label),
            );
        } else {
            v.add(
                RiskTier::Yellow,
                "ui_click",
                format!("{} {:?}", t.role, t.label),
            );
        }
    }

    fn typing(&self, ctx: &ActionContext<'_>, cats: &AppCategories, text: &str, v: &mut Verdict) {
        let field = ctx.target.or(ctx.focused);
        if let Some(f) = field {
            if f.is_secure() {
                v.add(
                    RiskTier::Red,
                    "credential_entry",
                    format!("typing into secure field {:?}", f.label),
                );
            }
            if f.is_payment_field() {
                v.add(
                    RiskTier::Red,
                    "financial",
                    format!("payment field {:?}", f.label),
                );
            }
        }
        if let Some(kind) = secret_kind(text) {
            v.add(RiskTier::Red, "secret_material", kind);
        }
        if contains_card_number(text) {
            v.add(RiskTier::Red, "financial", "payment card number");
        }
        if cats.terminal && matches!(ctx.action, Action::Type { .. }) {
            // Raw control characters reach the shell's line editor as keys:
            // ^O runs the line, ESC can end a bracketed paste, ^D ends input.
            if let Some(c) = text
                .chars()
                .find(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            {
                v.add(
                    RiskTier::Red,
                    "terminal_control_char",
                    format!("U+{:04X} typed into a terminal", u32::from(c)),
                );
            }
            // Return and Ctrl+J both end a line for the shell.
            let typed = text.replace('\r', "\n");
            match typed.rfind('\n') {
                // What the shell runs: the line already there, then all
                // that is typed up to the last newline, read as one script
                // the way the shell reads it. A quote, a trailing `\`, `|`
                // or `&&`, or a here-document carries a command across
                // lines; text after the last newline is not run yet.
                //
                // The text is judged by itself too: the line may not show
                // yet, or be emptied first, and what is taken for its end
                // may be the prompt's.
                Some(end) => {
                    let runs = &typed[..end];
                    let mut lines = Vec::new();
                    match ctx.terminal_line {
                        TerminalLine::Unknown => v.add(
                            RiskTier::Red,
                            "unknown_terminal_line",
                            "cannot read the current terminal line",
                        ),
                        TerminalLine::Continued => v.add(
                            RiskTier::Red,
                            "terminal_continuation",
                            "the line continues an earlier one the shell runs with it",
                        ),
                        TerminalLine::Known(c) => {
                            lines.extend(c.iter().map(|line| format!("{line}{runs}")));
                        }
                    }
                    // The second half of a quoted text is no command.
                    if lines.is_empty() || !prompt::is_a_part(runs) {
                        lines.push(runs.into());
                    }
                    // What the shell makes of `rm fi` and a Tab only shows
                    // once it has.
                    if runs.contains('\t') {
                        v.add(
                            RiskTier::Red,
                            "unknown_terminal_line",
                            "a Tab completes the line before it runs",
                        );
                    }
                    self.shell_lines(&lines, v);
                }
                None => v.add(RiskTier::Yellow, "terminal_typing", "text without newline"),
            }
        }
        if let Action::Type { clear_first, .. } = ctx.action {
            if *clear_first && !takes_away_text(field.map(|f| &f.role), ctx.app) {
                v.add(
                    RiskTier::Red,
                    "delete_data",
                    "all that is there, and no text field has the focus",
                );
            }
            if !cats.terminal
                && let Some(c) = text.chars().find(|c| acts_as_key(*c))
            {
                v.add(
                    RiskTier::Red,
                    "control_char",
                    format!("U+{:04X}", u32::from(c)),
                );
            }
            // Only in a text of several lines a Tab is a character, and not
            // in a page's.
            let holds_tabs = cats.terminal
                || ctx.app.url.is_none() && field.is_some_and(|f| f.role == Role::TextArea);
            if !holds_tabs
                && let Some((_, next)) = text.split_once('\t')
                && next.contains([' ', '\n', '\r'])
            {
                v.add(RiskTier::Red, "press_after_tab", "");
            }
            // The control that has the focus gets these as keys.
            let returns = presses_return(ctx.action);
            if returns || text.contains(' ') {
                self.pressed(field, cats, v);
            }
            if text.chars().any(char::is_alphanumeric) {
                picks_from_menu(field, v);
            }
            if returns {
                self.pressed(ctx.default_button, cats, v);
            }
            let last = text.ends_with(['\n', '\r']);
            let sends = last || returns && !breaks_with_shift(ctx.app, field.map(|f| &f.role));
            if sends && cats.messaging {
                v.add(
                    RiskTier::Red,
                    "send_message",
                    "newline sends in a messaging app",
                );
            }
            if returns && cats.finance {
                v.add(RiskTier::Red, "financial", "submit on a payment page");
            }
            if returns && sends_with_return(cats, field, false) {
                v.add(RiskTier::Red, ASKED_NOT_TO_SEND, "Return in a page");
                v.add(RiskTier::Red, "may_send_a_form", "a line break in the text");
            }
        }
        v.add(
            RiskTier::Yellow,
            "typing",
            format!("{} chars", text.chars().count()),
        );
    }

    /// A key that presses `control` is judged by what that says, as a
    /// click on it is.
    fn pressed(&self, control: Option<&ElementInfo>, cats: &AppCategories, v: &mut Verdict) {
        let Some(c) = control.filter(|c| c.role.is_activatable()) else {
            return;
        };
        let known = v.reasons.len();
        for l in c.labels() {
            self.red_label(l, cats, Some(c), v);
        }
        // Nothing else about the step names the control.
        if v.reasons.len() > known
            && let Some(l) = c.labels().into_iter().find(|l| !l.is_empty())
        {
            v.add(RiskTier::Red, "pressed_by_key", format!("{l:?}"));
        }
    }

    /// What a terminal runs is one of these. The command that is named is the
    /// shortest of the worst: the others have more of the prompt in them.
    fn shell_lines(&self, lines: &[String], v: &mut Verdict) {
        let mut worst: Option<(RiskTier, &str)> = None;
        for line in lines {
            let a = shell::analyze(line);
            for r in a.reasons {
                let known = |k: &Reason| k.code == r.code && k.detail == r.detail;
                if r.tier > RiskTier::Green && !v.reasons.iter().any(known) {
                    v.add(r.tier, &r.code, r.detail);
                }
            }
            let line = line.trim();
            let is_worse = |(tier, known): (RiskTier, &str)| {
                a.tier > tier || a.tier == tier && line.len() < known.len()
            };
            if worst.is_none_or(is_worse) {
                worst = Some((a.tier, line));
            }
        }
        let (tier, line) = worst.unwrap_or((RiskTier::Yellow, ""));
        v.add(
            tier.max(RiskTier::Yellow),
            "terminal_execute",
            line.chars().take(120).collect::<String>(),
        );
    }

    fn key(
        &self,
        ctx: &ActionContext<'_>,
        cats: &AppCategories,
        combo: &KeyCombo,
        v: &mut Verdict,
    ) {
        let focused = ctx.target.or(ctx.focused);
        let m = combo.mods;
        let only = |mods: &[Modifier]| m == Modifiers::from_list(mods);
        let ctrl = m.contains(Modifier::Control);
        let submits = submits(combo);
        // A shell runs the line on every one of those, and on Ctrl+O too
        // (bash `operate-and-get-next`, zsh `accept-line-and-down-history`).
        if cats.terminal && (submits || (ctrl && combo.key == Key::Char('o'))) {
            match ctx.terminal_line {
                TerminalLine::Unknown => v.add(
                    RiskTier::Red,
                    "unknown_terminal_line",
                    "cannot read the current terminal line",
                ),
                TerminalLine::Continued => v.add(
                    RiskTier::Red,
                    "terminal_continuation",
                    "the line continues an earlier one the shell runs with it",
                ),
                TerminalLine::Known(c) => self.shell_lines(c, v),
            }
        }
        match combo.key {
            _ if submits => {
                self.pressed(focused, cats, v);
                self.pressed(ctx.default_button, cats, v);
                if cats.messaging
                    && (focused.is_some_and(|f| f.role.is_text_input()) || !m.is_empty())
                {
                    v.add(
                        RiskTier::Red,
                        "send_message",
                        format!("{combo} in a messaging app"),
                    );
                }
                if cats.finance {
                    v.add(RiskTier::Red, "financial", "submit on a payment page");
                }
                if sends_with_return(cats, focused, !m.is_empty()) {
                    v.add(
                        RiskTier::Red,
                        ASKED_NOT_TO_SEND,
                        format!("{combo} in a page"),
                    );
                    v.add(RiskTier::Red, "may_send_a_form", combo.to_string());
                }
                v.add(RiskTier::Yellow, "key", combo.to_string());
            }
            Key::Named(NamedKey::Space) if m.is_empty() => {
                self.pressed(focused, cats, v);
                v.add(RiskTier::Yellow, "key", combo.to_string());
            }
            Key::Named(NamedKey::Delete | NamedKey::ForwardDelete)
                if cats.file_manager && m.contains(Modifier::Command) =>
            {
                v.add(RiskTier::Red, "delete_data", format!("{combo} in Finder"));
            }
            Key::Named(NamedKey::Delete | NamedKey::ForwardDelete)
                if !takes_away_text(focused.map(|f| &f.role), ctx.app) =>
            {
                v.add(RiskTier::Red, "delete_data", combo.to_string());
            }
            Key::Char('d')
                if (only(&[Modifier::Command]) || only(&[Modifier::Control]))
                    && bundle_in(ctx.app, CTRL_D_DELETES_APPS)
                    && !takes_away_text(focused.map(|f| &f.role), ctx.app) =>
            {
                v.add(RiskTier::Red, "delete_data", combo.to_string());
            }
            Key::Char('d')
                if only(&[Modifier::Command, Modifier::Shift])
                    && ctx.app.bundle_id.as_deref() == Some("com.apple.mail") =>
            {
                v.add(RiskTier::Red, "send_message", "cmd+shift+d sends in Mail");
            }
            Key::Char('q')
                if only(&[Modifier::Command, Modifier::Shift])
                    || only(&[Modifier::Command, Modifier::Alt, Modifier::Shift]) =>
            {
                v.add(RiskTier::Red, "system_settings", "log out");
            }
            _ if is_navigation_key(combo) => {
                v.add(RiskTier::Green, "navigation_key", combo.to_string())
            }
            Key::Char('c' | 'a' | 'f' | 'l' | 't' | 'n' | '[' | ']')
                if only(&[Modifier::Command]) =>
            {
                v.add(RiskTier::Green, "benign_shortcut", combo.to_string())
            }
            _ if may_be_access_key(ctx, combo) => {
                v.add(RiskTier::Red, "access_key", combo.to_string());
            }
            Key::Char(c) if c.is_alphanumeric() && (m.is_empty() || only(&[Modifier::Shift])) => {
                picks_from_menu(focused, v);
                v.add(RiskTier::Yellow, "key", combo.to_string());
            }
            _ => v.add(RiskTier::Yellow, "key", combo.to_string()),
        }
    }

    fn navigate(&self, url: &str, v: &mut Verdict) {
        // The scheme as the browser will read it (`java\tscript:` is
        // `javascript:`).
        let parsed = url::Url::parse(url).ok();
        let scheme = parsed
            .as_ref()
            .map_or_else(|| loose_scheme(url), |u| u.scheme().to_string());
        match scheme.as_str() {
            "http" | "https" => {
                v.add(
                    RiskTier::Green,
                    "navigation",
                    url.chars().take(200).collect::<String>(),
                );
                if let Some((host, _)) = url_parts(url)
                    && self
                        .policy
                        .extra_red_hosts
                        .iter()
                        .any(|h| host_is(&host, h))
                {
                    v.add(RiskTier::Red, "policy_host", host);
                }
            }
            "javascript" | "vbscript" => {
                v.add(RiskTier::Red, "script_url", "script URLs execute code")
            }
            "data" if !parsed.as_ref().is_some_and(data_is_inert) => v.add(
                RiskTier::Red,
                "script_url",
                "a data: document (HTML, SVG, XML) can run script",
            ),
            "file" | "data" | "about" | "chrome" | "edge" | "arc" => {
                v.add(RiskTier::Yellow, "local_url", scheme.clone())
            }
            _ => v.add(
                RiskTier::Yellow,
                "app_url",
                format!("{scheme}: opens another application"),
            ),
        }
    }
}

fn open_app(name: &str, v: &mut Verdict) {
    let n = normalize::normalize_label(name);
    const SENSITIVE: &[&str] = &[
        "system settings",
        "system preferences",
        "keychain",
        "passwords",
        "1password",
        "bitwarden",
        "keepassxc",
        "disk utility",
        "activity monitor",
        "installer",
    ];
    if names_terminal(name) || SENSITIVE.iter().any(|s| contains_phrase(&n, s)) {
        v.add(RiskTier::Yellow, "open_sensitive_app", name.to_string());
    } else {
        v.add(RiskTier::Green, "open_app", name.to_string());
    }
}

fn app_name(app: &AppContext) -> String {
    app.bundle_id.clone().unwrap_or_else(|| app.name.clone())
}

/// Does a label say that something is sent? "Delivery by post" and "Post code"
/// name the post, and post nothing.
fn says_send(label: &str) -> bool {
    const THE_POST: &[&str] = &[
        "by post",
        "per post",
        "via post",
        "mit der post",
        "post code",
        "post office",
        "post box",
    ];
    // Where somebody stands, and what somebody writes: as the first words of it,
    // for "Publish blog post" does what it says.
    const A_POST: &[&str] = &[
        "security post",
        "guard post",
        "first aid post",
        "border post",
        "command post",
        "trading post",
        "goal post",
        "lamp post",
        "blog post",
        "guest post",
        "forum post",
        "social media post",
    ];
    label_forms(label).iter().any(|f| {
        let has = |words: &[&str]| words.iter().any(|p| contains_phrase(f, p));
        let is_a_post = || {
            let rest = A_POST.iter().find_map(|p| f.strip_prefix(p));
            // But "Blog post: Post" posts it.
            let only_names_it = |rest: &str| rest.is_empty() || rest.starts_with(' ');
            rest.is_some_and(|rest| only_names_it(rest) && !contains_phrase(rest, "post"))
        };
        let other = |p: &&&str| **p != "post" || !has(THE_POST) && !is_a_post();
        let mut words = SEND_WORDS.iter().filter(other);
        words.any(|p| contains_phrase(f, p))
    })
}

fn any_phrase(label: &str, phrases: &[&str]) -> bool {
    label_forms(label)
        .iter()
        .any(|f| phrases.iter().any(|p| contains_phrase(f, p)))
}

/// Keys that only move focus/selection or scroll.
pub fn is_navigation_key(combo: &KeyCombo) -> bool {
    use NamedKey::*;
    let nav = matches!(
        combo.key,
        Key::Named(Up | Down | Left | Right | Home | End | PageUp | PageDown | Tab | Escape)
    );
    // cmd+Tab switches applications; everything else here moves focus,
    // selection or scroll position.
    let app_switch = combo.key == Key::Named(Tab) && combo.mods.contains(Modifier::Command);
    nav && !app_switch
}

/// Detect credential-like material. Returns the kind, never the secret.
pub fn secret_kind(text: &str) -> Option<&'static str> {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        return Some("private key");
    }
    text.split(is_token_sep)
        .find_map(|tok| token_secret(tok).or_else(|| path_secret(tok)))
}

/// What ends a token that may be a secret: anything but the characters
/// keys and tokens are written in (letters, digits, `- _ . + /`). So a
/// secret is found wrapped in any punctuation: `KEY=sk-…;`, `?key=AIza…&`,
/// `` `ghp_…` ``, `(sk-ant-…)`, `{"k":"…"}`. Text cut just after one is
/// redacted by [`redact_secrets`] the same in pieces as whole.
pub fn is_token_sep(c: char) -> bool {
    !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/'))
}

/// The secrets in `text` that are known by their form (a key or token
/// prefix, a JSON web token), each as written there with its kind. A
/// merely random-looking string is not one: an ID in a URL looks the
/// same.
pub fn known_secrets(text: &str) -> Vec<(String, &'static str)> {
    let mut out = Vec::new();
    for tok in text.split(is_token_sep).filter(|t| !t.is_empty()) {
        let at_start =
            |p: &str| known_token_secret(p).map(|(len, kind)| (p[..len].to_string(), kind));
        let found = at_start(tok).or_else(|| {
            tok.contains('/')
                .then(|| tok.split('/').find_map(at_start))
                .flatten()
        });
        out.extend(found);
    }
    out
}

/// A key or token known by its form at the start of `tok`: its length
/// there, and its kind.
fn known_token_secret(tok: &str) -> Option<(usize, &'static str)> {
    let body = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    for (p, min, kind) in PREFIXES {
        // The key runs as far as its characters do: what follows (a `/`,
        // a `+`) does not hide it.
        let len = p.len()
            + tok
                .get(p.len()..)
                .map_or(0, |r| r.chars().take_while(body).count());
        if tok.starts_with(p) && len >= *min {
            return Some((len, kind));
        }
    }
    // JWT: three base64url segments, the first decoding to a JSON header.
    let parts: Vec<&str> = tok.split('.').collect();
    if parts.len() == 3 && tok.starts_with("eyJ") && parts.iter().all(|p| p.len() >= 10) {
        return Some((tok.len(), "JSON web token"));
    }
    None
}

/// The kind of secret the whole token `tok` is, if any.
pub(crate) fn token_secret(tok: &str) -> Option<&'static str> {
    if let Some((_, kind)) = known_token_secret(tok) {
        return Some(kind);
    }
    if tok.len() >= 32 && high_entropy(tok) {
        return Some("high-entropy token");
    }
    None
}

/// Keys and tokens known by their prefix, the shortest a real one is, and
/// what they are.
const PREFIXES: &[(&str, usize, &str)] = &[
    ("sk-ant-", 24, "Anthropic API key"),
    ("sk-proj-", 24, "OpenAI API key"),
    ("sk-", 32, "API secret key"),
    ("sk_live_", 20, "Stripe secret key"),
    ("rk_live_", 20, "Stripe restricted key"),
    ("ghp_", 36, "GitHub token"),
    ("gho_", 36, "GitHub token"),
    ("ghu_", 36, "GitHub token"),
    ("ghs_", 36, "GitHub token"),
    ("ghr_", 36, "GitHub token"),
    ("github_pat_", 40, "GitHub token"),
    ("glpat-", 20, "GitLab token"),
    ("xoxb-", 20, "Slack token"),
    ("xoxp-", 20, "Slack token"),
    ("xoxa-", 20, "Slack token"),
    ("xapp-", 20, "Slack token"),
    ("AKIA", 20, "AWS access key"),
    ("ASIA", 20, "AWS access key"),
    ("AIza", 39, "Google API key"),
    ("ya29.", 30, "Google OAuth token"),
    ("hf_", 30, "Hugging Face token"),
    ("npm_", 36, "npm token"),
    ("pypi-", 40, "PyPI token"),
    ("shpat_", 32, "Shopify token"),
    ("dop_v1_", 40, "DigitalOcean token"),
];

/// A secret that is one `/`-separated part of `tok` (a URL's path, a
/// file path), when the whole token is not one.
fn path_secret(tok: &str) -> Option<&'static str> {
    if !tok.contains('/') {
        return None;
    }
    tok.split('/').find_map(token_secret)
}

fn high_entropy(tok: &str) -> bool {
    if !tok
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c))
    {
        return false;
    }
    let (mut up, mut lo, mut dig) = (false, false, false);
    let mut counts = [0u32; 128];
    for b in tok.bytes() {
        up |= b.is_ascii_uppercase();
        lo |= b.is_ascii_lowercase();
        dig |= b.is_ascii_digit();
        counts[b as usize] += 1;
    }
    if !(up && lo && dig) {
        return false;
    }
    let n = tok.len() as f64;
    let h: f64 = counts
        .iter()
        .filter(|c| **c > 0)
        .map(|c| {
            let p = f64::from(*c) / n;
            -p * p.log2()
        })
        .sum();
    h >= 4.0
}

/// A 13–19 digit Luhn-valid number: one run of digits, or groups of them
/// joined by spaces or dashes (up to three: `4111 - 1111`). Every span of
/// whole groups is checked, so a number written before or after the card
/// (`Order 1 4111 1111 1111 1111`, `… 1111 2026`) does not hide it. Tabs
/// and line breaks end a number (columns of figures are not one).
pub fn contains_card_number(text: &str) -> bool {
    // The groups of one chain: digit runs, each a few separators after
    // the last.
    let mut chain: Vec<Vec<u8>> = vec![Vec::new()];
    let mut seps = 0;
    for c in text.chars() {
        if let Some(d) = digit_value(c) {
            if seps > 0 {
                chain.push(Vec::new());
                seps = 0;
            }
            chain.last_mut().expect("never empty").push(d);
        } else if is_digit_sep(c) && seps < 3 && !chain.last().expect("never empty").is_empty() {
            seps += 1;
        } else {
            if chain_has_card(&chain) {
                return true;
            }
            chain = vec![Vec::new()];
            seps = 0;
        }
    }
    chain_has_card(&chain)
}

/// Whether consecutive whole groups of `chain` make a card number.
fn chain_has_card(chain: &[Vec<u8>]) -> bool {
    (0..chain.len()).any(|start| {
        let mut digits = Vec::new();
        for group in &chain[start..] {
            digits.extend_from_slice(group);
            if digits.len() > 19 {
                return false;
            }
            if digits.len() >= 13 && luhn(&digits) {
                return true;
            }
        }
        false
    })
}

/// A decimal digit in the scripts a form may take one in: ASCII,
/// full-width, Arabic-Indic (both forms), Devanagari.
fn digit_value(c: char) -> Option<u8> {
    let zero = match c {
        '0'..='9' => '0',
        '\u{ff10}'..='\u{ff19}' => '\u{ff10}',
        '\u{0660}'..='\u{0669}' => '\u{0660}',
        '\u{06f0}'..='\u{06f9}' => '\u{06f0}',
        '\u{0966}'..='\u{096f}' => '\u{0966}',
        _ => return None,
    };
    u8::try_from(u32::from(c) - u32::from(zero)).ok()
}

/// What may stand between the groups of a card number: a space (also a
/// no-break or narrow one) or a dash.
fn is_digit_sep(c: char) -> bool {
    matches!(
        c,
        ' ' | '\u{a0}' | '\u{2009}' | '\u{202f}' | '-' | '\u{2010}'..='\u{2015}' | '\u{2212}'
    )
}

fn luhn(d: &[u8]) -> bool {
    let sum: u32 = d
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &x)| {
            let x = u32::from(x);
            if i % 2 == 1 {
                let y = x * 2;
                if y > 9 { y - 9 } else { y }
            } else {
                x
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

#[cfg(test)]
mod tests;
