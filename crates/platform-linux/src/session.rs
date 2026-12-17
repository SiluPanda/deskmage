//! What kind of graphical session this is: Wayland or X11.

/// The display server opendive talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayKind {
    Wayland,
    X11,
    /// No graphical session (a console, ssh, a service).
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub display: DisplayKind,
    /// `XDG_CURRENT_DESKTOP` (`GNOME`, `KDE`, `ubuntu:GNOME`).
    pub desktop: Option<String>,
    /// `DISPLAY`, for X11 (also set for Xwayland under Wayland).
    pub x11_display: Option<String>,
}

impl Session {
    /// This process's session.
    pub fn current() -> Session {
        Session::from_env(|k| std::env::var(k).ok())
    }

    /// `XDG_SESSION_TYPE` decides; without it, a Wayland socket means
    /// Wayland and an X display means X11.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Session {
        let set = |k: &str| env(k).filter(|v| !v.trim().is_empty());
        let display = match set("XDG_SESSION_TYPE")
            .as_deref()
            .map(str::to_lowercase)
            .as_deref()
        {
            Some("wayland") => DisplayKind::Wayland,
            Some("x11") => DisplayKind::X11,
            _ if set("WAYLAND_DISPLAY").is_some() => DisplayKind::Wayland,
            _ if set("DISPLAY").is_some() => DisplayKind::X11,
            _ => DisplayKind::None,
        };
        Session {
            display,
            desktop: set("XDG_CURRENT_DESKTOP"),
            x11_display: set("DISPLAY"),
        }
    }

    pub fn is_gnome(&self) -> bool {
        self.desktop
            .as_deref()
            .is_some_and(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("gnome")))
    }

    pub fn describe(&self) -> String {
        let kind = match self.display {
            DisplayKind::Wayland => "Wayland",
            DisplayKind::X11 => "X11",
            DisplayKind::None => "no graphical session",
        };
        match &self.desktop {
            Some(d) => format!("{kind} ({d})"),
            None => kind.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn the_session_type_decides_then_the_sockets() {
        let s = Session::from_env(env(&[
            ("XDG_SESSION_TYPE", "wayland"),
            ("DISPLAY", ":0"),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
        ]));
        assert_eq!(
            s.display,
            DisplayKind::Wayland,
            "Xwayland's DISPLAY does not make it X11"
        );
        assert!(s.is_gnome());
        assert_eq!(s.describe(), "Wayland (ubuntu:GNOME)");
        assert_eq!(
            Session::from_env(env(&[("XDG_SESSION_TYPE", "x11")])).display,
            DisplayKind::X11
        );
        assert_eq!(
            Session::from_env(env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":1")])).display,
            DisplayKind::Wayland
        );
        assert_eq!(
            Session::from_env(env(&[("XDG_SESSION_TYPE", "tty"), ("DISPLAY", ":1")])).display,
            DisplayKind::X11
        );
        let none = Session::from_env(env(&[("XDG_SESSION_TYPE", "tty")]));
        assert_eq!(none.display, DisplayKind::None);
        assert!(!none.is_gnome());
    }
}
