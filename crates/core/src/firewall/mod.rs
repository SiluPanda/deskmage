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

pub mod normalize;
pub mod shell;
mod tools;

pub use tools::redact_secrets;

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::action::{Action, ExecMode};
use crate::keys::{Key, KeyCombo, Modifier, Modifiers, NamedKey};
use crate::snapshot::{AppContext, Role};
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

    /// Human-readable summary of the reasons at the verdict's tier.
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
            || self.autocomplete.as_deref().is_some_and(|a| {
                let a = a.to_ascii_lowercase();
                a.contains("password") || a.contains("one-time-code")
            })
    }

    /// A card field (`autocomplete="cc-…"`).
    pub fn is_payment_field(&self) -> bool {
        self.autocomplete
            .as_deref()
            .is_some_and(|a| a.to_ascii_lowercase().starts_with("cc-"))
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

/// What pressing Return in a terminal would execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalLine {
    /// The current input line could not be determined.
    Unknown,
    /// Candidate readings of the current input line (e.g. with and without a
    /// guessed prompt prefix). The firewall takes the worst case.
    Known(Vec<String>),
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

fn bundle_in(app: &AppContext, list: &[&str]) -> bool {
    app.bundle_id
        .as_deref()
        .is_some_and(|b| list.iter().any(|x| x.eq_ignore_ascii_case(b)))
}

/// `(host, path)` of an http(s) URL, lower-cased; `None` for other schemes.
fn url_parts(url: &str) -> Option<(String, String)> {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    Some((host.to_string(), path.to_string()))
}

impl AppCategories {
    pub fn of(app: &AppContext, policy: &Policy) -> Self {
        let mut c = AppCategories {
            messaging: bundle_in(app, MESSAGING_APPS),
            terminal: bundle_in(app, TERMINAL_APPS),
            system_settings: bundle_in(app, SYSTEM_SETTINGS_APPS),
            security_prompt: bundle_in(app, SECURITY_PROMPT_APPS),
            credential_store: bundle_in(app, CREDENTIAL_STORE_APPS),
            finance: false,
            file_manager: bundle_in(app, FILE_MANAGER_APPS),
        };
        if let Some((host, path)) = app.url.as_deref().and_then(url_parts) {
            let host_is = |h: &str| host == h || host.ends_with(&format!(".{h}"));
            if MESSAGING_HOSTS.iter().any(|h| host_is(h)) {
                c.messaging = true;
            }
            if FINANCE_HOST_WORDS.iter().any(|w| host.contains(w))
                || FINANCE_PATH_WORDS.iter().any(|w| path.contains(w))
            {
                c.finance = true;
            }
            if policy
                .extra_red_hosts
                .iter()
                .any(|h| host_is(&h.to_ascii_lowercase()))
            {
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
    "open anyway",
    "change password",
    "reset password",
    "disable two factor",
    "turn off two factor",
    "remove passkey",
    "enable full disk access",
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
        let cats = AppCategories::of(ctx.app, &self.policy);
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
            Action::SetValue { value, .. } => self.typing(ctx, &cats, value, &mut v),
            Action::Key { combo, .. } => self.key(ctx, &cats, combo, &mut v),
            Action::Drag { .. } => {
                v.add(RiskTier::Yellow, "drag", "");
                if let Some(t) = ctx.drop_target
                    && t.labels()
                        .iter()
                        .any(|l| any_phrase(l, &["trash", "bin", "delete"]))
                {
                    v.add(
                        RiskTier::Red,
                        "delete_data",
                        format!("drop onto {:?}", t.label),
                    );
                }
            }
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

    fn red_label(&self, label: &str, cats: &AppCategories, v: &mut Verdict) {
        if any_phrase(label, SEND_WORDS) {
            v.add(RiskTier::Red, "send_message", format!("{label:?}"));
        }
        if any_phrase(label, DELETE_WORDS) {
            v.add(RiskTier::Red, "delete_data", format!("{label:?}"));
        }
        if any_phrase(label, FINANCE_WORDS) {
            v.add(RiskTier::Red, "financial", format!("{label:?}"));
        }
        if any_phrase(label, ALWAYS_RED_SECURITY_WORDS) {
            v.add(RiskTier::Red, "security_change", format!("{label:?}"));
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
        if cats.finance && any_phrase(label, SUBMIT_WORDS) {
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
        let Some(t) = target.filter(|t| !t.is_unidentified()) else {
            // A coordinate click whose element could not be identified.
            if cats.messaging || cats.finance || cats.terminal {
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
                self.red_label(l, cats, v);
            }
            return;
        };
        for l in t.labels() {
            self.red_label(l, cats, v);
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
            let segs: Vec<&str> = text.split(['\n', '\r']).collect();
            if segs.len() > 1 {
                for (i, seg) in segs[..segs.len() - 1].iter().enumerate() {
                    let lines: Vec<String> = if i == 0 {
                        match ctx.terminal_line {
                            TerminalLine::Unknown => {
                                v.add(
                                    RiskTier::Red,
                                    "unknown_terminal_line",
                                    "cannot read the current terminal line",
                                );
                                vec![(*seg).to_string()]
                            }
                            TerminalLine::Known(c) if c.is_empty() => vec![(*seg).to_string()],
                            TerminalLine::Known(c) => {
                                c.iter().map(|p| format!("{p}{seg}")).collect()
                            }
                        }
                    } else {
                        vec![(*seg).to_string()]
                    };
                    for line in lines {
                        self.shell_line(&line, v);
                    }
                }
            } else {
                v.add(RiskTier::Yellow, "terminal_typing", "text without newline");
            }
        }
        if cats.messaging
            && matches!(ctx.action, Action::Type { .. })
            && text.contains(['\n', '\r'])
        {
            v.add(
                RiskTier::Red,
                "send_message",
                "newline sends in a messaging app",
            );
        }
        v.add(
            RiskTier::Yellow,
            "typing",
            format!("{} chars", text.chars().count()),
        );
    }

    fn shell_line(&self, line: &str, v: &mut Verdict) {
        let a = shell::analyze(line);
        for r in a.reasons {
            if r.tier > RiskTier::Green {
                v.add(r.tier, &r.code, r.detail);
            }
        }
        v.add(
            a.tier.max(RiskTier::Yellow),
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
        // Return with any modifiers, and its control-code twins Ctrl+M (CR)
        // and Ctrl+J (LF), submit the focused line or field.
        let submits = combo.key == Key::Named(NamedKey::Return)
            || (ctrl && matches!(combo.key, Key::Char('m' | 'j')));
        // A shell runs the line on every one of those, and on Ctrl+O too
        // (bash `operate-and-get-next`, zsh `accept-line-and-down-history`).
        if cats.terminal && (submits || (ctrl && combo.key == Key::Char('o'))) {
            match ctx.terminal_line {
                TerminalLine::Unknown => v.add(
                    RiskTier::Red,
                    "unknown_terminal_line",
                    "cannot read the current terminal line",
                ),
                TerminalLine::Known(c) if c.is_empty() => self.shell_line("", v),
                TerminalLine::Known(c) => {
                    for line in c {
                        self.shell_line(line, v);
                    }
                }
            }
        }
        match combo.key {
            _ if submits => {
                if let Some(f) = focused
                    && f.role.is_activatable()
                {
                    for l in f.labels() {
                        self.red_label(l, cats, v);
                    }
                }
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
                v.add(RiskTier::Yellow, "key", combo.to_string());
            }
            Key::Named(NamedKey::Space) if m.is_empty() => {
                if let Some(f) = focused
                    && f.role.is_activatable()
                {
                    for l in f.labels() {
                        self.red_label(l, cats, v);
                    }
                }
                v.add(RiskTier::Yellow, "key", combo.to_string());
            }
            Key::Named(NamedKey::Delete | NamedKey::ForwardDelete)
                if cats.file_manager && m.contains(Modifier::Command) =>
            {
                v.add(RiskTier::Red, "delete_data", format!("{combo} in Finder"));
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
            _ => v.add(RiskTier::Yellow, "key", combo.to_string()),
        }
    }

    fn navigate(&self, url: &str, v: &mut Verdict) {
        let lower = url.trim().to_ascii_lowercase();
        let scheme = lower.split(':').next().unwrap_or("");
        match scheme {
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
                        .any(|h| host == h.to_ascii_lowercase())
                {
                    v.add(RiskTier::Red, "policy_host", host);
                }
            }
            "javascript" | "vbscript" => {
                v.add(RiskTier::Red, "script_url", "script URLs execute code")
            }
            "data" if lower.contains("html") || lower.contains("javascript") => {
                v.add(RiskTier::Red, "script_url", "data: document")
            }
            "file" | "data" | "about" | "chrome" | "edge" | "arc" => {
                v.add(RiskTier::Yellow, "local_url", scheme.to_string())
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
        "terminal",
        "iterm",
        "warp",
        "ghostty",
        "kitty",
        "alacritty",
        "wezterm",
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
    if SENSITIVE.iter().any(|s| contains_phrase(&n, s)) {
        v.add(RiskTier::Yellow, "open_sensitive_app", name.to_string());
    } else {
        v.add(RiskTier::Green, "open_app", name.to_string());
    }
}

fn app_name(app: &AppContext) -> String {
    app.bundle_id.clone().unwrap_or_else(|| app.name.clone())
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
    for tok in text.split(|c: char| {
        c.is_whitespace() || c == '"' || c == '\'' || c == '=' || c == ':' || c == ','
    }) {
        for (p, min, kind) in PREFIXES {
            if tok.starts_with(p)
                && tok.len() >= *min
                && tok[p.len()..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            {
                return Some(kind);
            }
        }
        // JWT: three base64url segments, the first decoding to a JSON header.
        let parts: Vec<&str> = tok.split('.').collect();
        if parts.len() == 3 && tok.starts_with("eyJ") && parts.iter().all(|p| p.len() >= 10) {
            return Some("JSON web token");
        }
        if tok.len() >= 32 && high_entropy(tok) {
            return Some("high-entropy token");
        }
    }
    None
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

/// 13–19 digit Luhn-valid sequences (spaces/dashes allowed between groups).
pub fn contains_card_number(text: &str) -> bool {
    let mut digits: Vec<u8> = Vec::new();
    let check = |d: &[u8]| (13..=19).contains(&d.len()) && luhn(d);
    let mut prev_sep = false;
    for c in text.chars() {
        if let Some(d) = c.to_digit(10) {
            digits.push(d as u8);
            prev_sep = false;
        } else if (c == ' ' || c == '-') && !digits.is_empty() && !prev_sep {
            prev_sep = true;
        } else {
            if check(&digits) {
                return true;
            }
            digits.clear();
            prev_sep = false;
        }
    }
    check(&digits)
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
