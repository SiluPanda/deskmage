//! What this Linux desktop offers deskmage, for `deskmage doctor`.
//!
//! Every check only looks: it starts no portal session (that would ask
//! the user), loads no sound module, opens no secret, and reads nothing
//! from the input devices it counts. Gathering the facts ([`Facts::gather`])
//! is apart from judging them ([`judge`]), which is tested.

use std::path::Path;

use deskmage_core::overlay::Font;
use deskmage_core::platform::PlatformResult;
use deskmage_core::shadow::{Sandbox, bwrap, landlock_available};

use crate::audio::Tools;
use crate::dbus::{BusThread, call, from_zbus, property};
use crate::input::watch::event_devices;
use crate::kwin::KwinWindows;
use crate::portal;
use crate::session::{DisplayKind, Session};
use crate::xsettings::Settings;

const GNOME: &str = "GNOME tells where the window in front is";
const KDE: &str = "KDE tells where the windows are";

/// One thing deskmage needs, and whether it is there.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    /// What was found.
    pub found: String,
    /// What to do when it is missing.
    pub fix: &'static str,
}

/// The X server's extensions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct X11Facts {
    pub xtest: bool,
    /// XInput's version.
    pub xinput: Option<(u32, u32)>,
    pub shape: bool,
    pub render: bool,
    /// A compositing manager runs.
    pub composited: bool,
}

/// What the desktop has.
#[derive(Clone, Debug, PartialEq)]
pub struct Facts {
    pub session: Session,
    /// `org.a11y.Status.IsEnabled`, or why it could not be read.
    pub a11y: Result<bool, String>,
    /// The portal interfaces' versions.
    pub screenshot_portal: Option<u32>,
    pub remote_desktop_portal: Option<u32>,
    /// Who tells where windows are on Wayland: GNOME's shell, or KDE's KWin.
    pub tells: Option<&'static str>,
    /// The X display (XWayland's on Wayland), if one answers.
    pub x11: Option<X11Facts>,
    /// Keyboards among the event devices, and how many of them deskmage
    /// may read.
    pub keyboards: (usize, usize),
    /// The sound server's name (`pactl info`), or what is missing.
    pub audio: Result<String, String>,
    /// The Secret Service: running, or started on demand.
    pub secrets: Option<&'static str>,
    pub sandbox: String,
    pub sandboxed: bool,
    /// bubblewrap is installed, whether it works here or not.
    pub bwrap: bool,
    pub landlock: Option<bool>,
    pub font: Option<String>,
}

/// `pactl info`'s server name.
pub fn pactl_server(info: &str) -> Option<String> {
    info.lines()
        .find_map(|l| l.strip_prefix("Server Name:"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl Facts {
    /// Look at this desktop.
    pub fn gather() -> Facts {
        let session = Session::current();
        let bus = BusThread::start("deskmage-doctor").ok();
        let version = |iface: &'static str| {
            bus.as_ref()
                .and_then(|b| b.block(async move { Ok(portal_version(iface).await) }).ok())
                .and_then(Result::ok)
        };
        let screenshot_portal = version(portal::SCREENSHOT);
        let remote_desktop_portal = version(portal::REMOTE_DESKTOP);
        let a11y = match &bus {
            None => Err("no D-Bus".to_string()),
            Some(b) => b
                .block(async { Ok(accessibility_is_on().await) })
                .unwrap_or_else(|e| Err(e.to_string())),
        };
        let gnome = |b: &BusThread| {
            let runs = b.block(async { runs(&on_the_bus().await?, "org.gnome.Shell").await });
            runs.unwrap_or(false).then_some(GNOME)
        };
        let kde = || KwinWindows::new().is_ok().then_some(KDE);
        let wayland = session.display == DisplayKind::Wayland;
        let tells = bus.as_ref().filter(|_| wayland);
        let tells = tells.and_then(|b| gnome(b).or_else(kde));
        let secrets = bus.as_ref().and_then(|b| {
            b.block(async {
                let c = on_the_bus().await?;
                if runs(&c, "org.freedesktop.secrets").await? {
                    return Ok(Some("running"));
                }
                let names: Vec<String> =
                    call(&c, DBUS, DBUS_PATH, DBUS, "ListActivatableNames", &()).await?;
                Ok(names
                    .iter()
                    .any(|n| n == "org.freedesktop.secrets")
                    .then_some("started on demand"))
            })
            .ok()
            .flatten()
        });
        let keyboards: Vec<_> =
            event_devices(Path::new("/sys/class/input"), Path::new("/dev/input"))
                .into_iter()
                .filter(|d| d.keyboard)
                .collect();
        let readable = keyboards
            .iter()
            .filter(|d| std::fs::File::open(&d.node).is_ok())
            .count();
        let audio = match Tools::from_path() {
            None => Err("pactl, parec or pacat is not installed".to_string()),
            Some(t) => match std::process::Command::new(&t.pactl).arg("info").output() {
                Ok(o) if o.status.success() => pactl_server(&String::from_utf8_lossy(&o.stdout))
                    .ok_or_else(|| "pactl info named no server".to_string()),
                Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => Err(e.to_string()),
            },
        };
        let sandbox = Sandbox::detect();
        Facts {
            x11: x11_facts(),
            session,
            a11y,
            screenshot_portal,
            remote_desktop_portal,
            tells,
            keyboards: (keyboards.len(), readable),
            audio,
            secrets,
            sandbox: sandbox.describe().to_string(),
            sandboxed: sandbox.is_sandboxed(),
            bwrap: bwrap().is_some(),
            landlock: landlock_available(),
            font: font_file(),
        }
    }
}

/// The file of the overlay's font: the one of the desktop's own windows, if
/// it says and deskmage knows it.
fn font_file() -> Option<String> {
    let settings = crate::capture::connect_display().map(|(c, s)| Settings::read(&c, s));
    let settings = settings.unwrap_or_default();
    let (regular, _) = Font::find(&Font::system_dirs(), settings.font())?;
    Some(regular.file_name()?.to_string_lossy().to_string())
}

/// The X screen's monitors (XWayland's on Wayland), if an X display
/// answers.
pub fn displays() -> Vec<deskmage_core::geometry::DisplayInfo> {
    crate::capture::connect_display()
        .ok()
        .and_then(|(c, s)| crate::capture::x11_displays(&c, s).ok())
        .unwrap_or_default()
}

/// Whether the desktop's accessibility is on. GTK apps tell what they show
/// either way; browsers and Qt apps look at this when they start.
pub async fn accessibility_is_on() -> Result<bool, String> {
    let c = zbus::Connection::session()
        .await
        .map_err(|e| e.to_string())?;
    let (iface, name) = IS_ENABLED;
    property::<bool>(&c, A11Y, A11Y_PATH, iface, name)
        .await
        .map_err(|e| e.to_string())
}

/// Turn the desktop's accessibility on. It stays on: the desktop keeps it
/// with its settings.
pub async fn turn_accessibility_on() -> Result<(), String> {
    let c = zbus::Connection::session()
        .await
        .map_err(|e| e.to_string())?;
    let (iface, name) = IS_ENABLED;
    let on = (iface, name, zbus::Variant::from(true));
    let properties = "org.freedesktop.DBus.Properties";
    c.call_method(Some(A11Y), A11Y_PATH, Some(properties), "Set", &on)
        .await
        .map_err(|e| e.to_string())?;
    match accessibility_is_on().await? {
        true => Ok(()),
        false => Err("the desktop left it off".into()),
    }
}

/// Who knows whether the desktop's accessibility is on, and what it is
/// called there.
const A11Y: &str = "org.a11y.Bus";
const A11Y_PATH: &str = "/org/a11y/bus";
const IS_ENABLED: (&str, &str) = ("org.a11y.Status", "IsEnabled");

/// The session bus's own name and interface, and its object.
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

async fn on_the_bus() -> PlatformResult<zbus::Connection> {
    zbus::Connection::session()
        .await
        .map_err(|e| from_zbus(e, "the session bus"))
}

/// Whether something answers to `name` on the bus. It starts nothing.
async fn runs(c: &zbus::Connection, name: &str) -> PlatformResult<bool> {
    call(c, DBUS, DBUS_PATH, DBUS, "NameHasOwner", &(name,)).await
}

async fn portal_version(iface: &'static str) -> Result<u32, String> {
    let c = zbus::Connection::session()
        .await
        .map_err(|e| e.to_string())?;
    property::<u32>(&c, portal::BUS, portal::PATH, iface, "version")
        .await
        .map_err(|e| e.to_string())
}

fn x11_facts() -> Option<X11Facts> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xinput::ConnectionExt as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    let (conn, screen) = crate::capture::connect_display().ok()?;
    let has = |name: &str| {
        conn.query_extension(name.as_bytes())
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.present)
    };
    let xinput = conn
        .xinput_xi_query_version(2, 2)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|v| (u32::from(v.major_version), u32::from(v.minor_version)));
    let composited = crate::capture::atom(&conn, &format!("_NET_WM_CM_S{screen}"))
        .ok()
        .and_then(|a| conn.get_selection_owner(a).ok())
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.owner != x11rb::NONE);
    let _ = conn.setup();
    Some(X11Facts {
        xtest: has("XTEST"),
        xinput,
        shape: has("SHAPE"),
        render: has("RENDER"),
        composited,
    })
}

/// What deskmage can do with `f`.
pub fn judge(f: &Facts) -> Vec<Check> {
    let wayland = f.session.display == DisplayKind::Wayland;
    let x = f.x11.as_ref();
    let mut out = vec![Check {
        name: "Desktop session",
        ok: f.session.display != DisplayKind::None,
        found: f.session.describe(),
        fix: "run deskmage inside a graphical session (DISPLAY or WAYLAND_DISPLAY)",
    }];
    out.push(Check {
        name: "Accessibility",
        ok: f.a11y == Ok(true),
        found: match &f.a11y {
            Ok(true) => "AT-SPI2 on".into(),
            Ok(false) => "AT-SPI2 off: browsers and Qt apps do not tell what they show".into(),
            Err(e) => format!("no AT-SPI2 bus: {e}"),
        },
        fix: match &f.a11y {
            Err(_) => "install at-spi2-core, then log out and in again",
            _ => {
                "gsettings set org.gnome.desktop.interface toolkit-accessibility true, then restart them"
            }
        },
    });
    if wayland {
        out.push(Check {
            name: "Screen",
            ok: f.screenshot_portal.is_some() && f.remote_desktop_portal.is_some(),
            found: match (f.screenshot_portal, f.remote_desktop_portal) {
                (Some(_), Some(_)) => {
                    "portal screenshots, if you allow them; no live frames on Wayland".into()
                }
                (Some(_), None) => "portal screenshots, but no RemoteDesktop to place them".into(),
                _ => "no Screenshot portal".into(),
            },
            fix: "install xdg-desktop-portal and your desktop's backend (-gnome or -kde)",
        });
        out.push(Check {
            name: "Synthetic input",
            ok: f.remote_desktop_portal.is_some(),
            found: f.remote_desktop_portal.map_or_else(
                || "no RemoteDesktop portal".into(),
                |v| {
                    let asks = if v < 2 { "each time" } else { "the first time" };
                    format!("RemoteDesktop portal v{v}: asks you {asks}")
                },
            ),
            fix: "a portal backend with RemoteDesktop: GNOME or KDE (wlroots has none)",
        });
        out.push(Check {
            name: "Clicks",
            ok: f.tells.is_some(),
            found: f.tells.map(String::from).unwrap_or_else(|| {
                "this desktop does not tell where windows are: controls are pressed through \
                 accessibility, and nothing is clicked"
                    .into()
            }),
            fix: "log in to GNOME or KDE Plasma 6, or to an X11 session if your desktop has one",
        });
        let (all, readable) = f.keyboards;
        out.push(Check {
            name: "Kill switch",
            ok: readable > 0,
            found: format!("{readable} of {all} keyboards readable"),
            fix: "sudo usermod -aG input $USER, then log out and back in",
        });
    } else {
        out.push(Check {
            name: "Screen",
            ok: x.is_some(),
            found: match x {
                Some(x) if x.render => "X11, scaled by XRender".into(),
                Some(_) => "X11".into(),
                None => "no X display".into(),
            },
            fix: "run deskmage in the X session (DISPLAY)",
        });
        out.push(Check {
            name: "Synthetic input",
            ok: x.is_some_and(|x| x.xtest),
            found: if x.is_some_and(|x| x.xtest) {
                "XTEST".into()
            } else {
                "no XTEST".into()
            },
            fix: "the X server needs its XTEST extension",
        });
        let xi = x.and_then(|x| x.xinput);
        out.push(Check {
            name: "Kill switch",
            ok: xi.is_some_and(|v| v >= (2, 1)),
            found: xi.map_or_else(
                || "no XInput2".into(),
                |(a, b)| format!("XInput {a}.{b} raw events"),
            ),
            fix: "the X server needs XInput 2.1 or later",
        });
    }
    out.push(Check {
        name: "Overlay",
        ok: x.is_some_and(|x| x.shape && x.xinput.is_some()) && f.font.is_some(),
        found: match (x, &f.font) {
            (None, _) if wayland => "no XWayland display".into(),
            (None, _) => "no X display".into(),
            (Some(x), _) if !x.shape => "no SHAPE extension".into(),
            (Some(_), None) => "no font".into(),
            (Some(x), Some(font)) => format!(
                "{}, {font}",
                if x.composited {
                    "translucent window"
                } else {
                    "cut-out window (no compositor)"
                }
            ),
        },
        fix: "an X display (XWayland on Wayland) and a font such as DejaVu Sans",
    });
    out.push(Check {
        name: "Voice audio",
        ok: f.audio.is_ok(),
        found: match &f.audio {
            Ok(s) => format!("{s}; echo cancelling is loaded per voice session"),
            Err(e) => e.clone(),
        },
        fix: "install pulseaudio-utils (pactl, parec, pacat): it works with PipeWire too",
    });
    out.push(Check {
        name: "Secret Service",
        ok: f.secrets.is_some(),
        found: f.secrets.unwrap_or("none on the session bus").into(),
        fix: "install gnome-keyring or KWallet, or set the key in the environment",
    });
    let blocked = f.bwrap && !f.sandboxed;
    out.push(Check {
        name: "Shell sandbox",
        ok: f.sandboxed,
        found: format!(
            "{}{}",
            if blocked {
                "bubblewrap is installed, but may not start here"
            } else {
                &f.sandbox
            },
            match f.landlock {
                Some(true) => "; kernel has Landlock",
                Some(false) => "; kernel has no Landlock",
                None => "",
            }
        ),
        fix: if blocked {
            "Ubuntu's AppArmor needs a profile for it (bwrap-userns-restrict, in the package apparmor-profiles); without it shell commands run unconfined (each still needs your yes)"
        } else {
            "install bubblewrap (bwrap); without it shell commands run unconfined (each still needs your yes)"
        },
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(display: DisplayKind) -> Facts {
        Facts {
            session: Session {
                display,
                desktop: Some("GNOME".into()),
                x11_display: Some(":0".into()),
            },
            a11y: Ok(true),
            screenshot_portal: Some(1),
            remote_desktop_portal: Some(2),
            tells: Some(GNOME),
            x11: Some(X11Facts {
                xtest: true,
                xinput: Some((2, 3)),
                shape: true,
                render: true,
                composited: true,
            }),
            keyboards: (2, 0),
            audio: Ok("PulseAudio (on PipeWire 1.0.5)".into()),
            secrets: Some("running"),
            sandbox: "bubblewrap".into(),
            sandboxed: true,
            bwrap: true,
            landlock: Some(true),
            font: Some("DejaVuSans.ttf".into()),
        }
    }

    fn check<'a>(c: &'a [Check], name: &str) -> &'a Check {
        c.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn on_x11_the_x_server_answers_for_screen_input_and_the_kill_switch() {
        let mut f = facts(DisplayKind::X11);
        let c = judge(&f);
        assert!(c.iter().all(|c| c.ok), "{c:#?}");
        assert_eq!(check(&c, "Kill switch").found, "XInput 2.3 raw events");
        f.x11.as_mut().unwrap().xinput = Some((2, 0));
        f.x11.as_mut().unwrap().composited = false;
        let c = judge(&f);
        assert!(!check(&c, "Kill switch").ok);
        assert_eq!(
            check(&c, "Overlay").found,
            "cut-out window (no compositor), DejaVuSans.ttf"
        );
        f.x11 = None;
        let c = judge(&f);
        for name in ["Screen", "Synthetic input", "Kill switch", "Overlay"] {
            assert!(!check(&c, name).ok, "{name}");
        }
    }

    #[test]
    fn on_wayland_the_portals_and_the_input_group_decide() {
        let mut f = facts(DisplayKind::Wayland);
        let c = judge(&f);
        // No keyboard deskmage may read: no kill switch, so it will not drive.
        let k = check(&c, "Kill switch");
        assert!(!k.ok && k.found == "0 of 2 keyboards readable" && k.fix.contains("input"));
        f.keyboards = (2, 2);
        f.remote_desktop_portal = None;
        let c = judge(&f);
        assert!(check(&c, "Kill switch").ok);
        assert!(!check(&c, "Synthetic input").ok && !check(&c, "Screen").ok);
        f.x11 = None;
        assert_eq!(check(&judge(&f), "Overlay").found, "no XWayland display");
        // Only GNOME's shell and KDE's KWin tell where windows are.
        assert!(check(&judge(&f), "Clicks").ok);
        f.tells = None;
        let c = judge(&f);
        assert!(
            !check(&c, "Clicks").ok && check(&c, "Clicks").found.contains("nothing is clicked")
        );
    }

    #[test]
    fn what_is_off_says_how_to_turn_it_on() {
        let mut f = facts(DisplayKind::X11);
        f.a11y = Ok(false);
        f.audio = Err("pactl, parec or pacat is not installed".into());
        f.secrets = None;
        f.sandboxed = false;
        f.bwrap = false;
        f.sandbox = "nothing".into();
        f.landlock = Some(false);
        f.session.display = DisplayKind::None;
        let c = judge(&f);
        for name in [
            "Desktop session",
            "Accessibility",
            "Voice audio",
            "Secret Service",
            "Shell sandbox",
        ] {
            let c = check(&c, name);
            assert!(!c.ok && !c.fix.is_empty(), "{name}");
        }
        assert_eq!(
            check(&c, "Shell sandbox").found,
            "nothing; kernel has no Landlock"
        );
        // Turning on what is not there would not help.
        assert!(check(&c, "Accessibility").fix.starts_with("gsettings"));
        f.a11y = Err("it is not running".into());
        assert!(
            check(&judge(&f), "Accessibility")
                .fix
                .starts_with("install at-spi2-core")
        );
        // Installing what is there would not help.
        f.bwrap = true;
        let c = judge(&f);
        let c = check(&c, "Shell sandbox");
        assert!(
            !c.ok && c.found.starts_with("bubblewrap is installed") && !c.fix.contains("install ")
        );
        assert_eq!(
            pactl_server("Server String: x\nServer Name: PulseAudio (on PipeWire 1.2.7)\n"),
            Some("PulseAudio (on PipeWire 1.2.7)".into())
        );
        assert_eq!(pactl_server("Server Name:   \n"), None);
    }
}
