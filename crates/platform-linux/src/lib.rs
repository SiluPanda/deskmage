//! # deskmage-platform-linux
//!
//! The Linux backend, behind the same core traits as macOS, in safe Rust
//! with no C library linked (D-Bus by `zbus`, X11 by `x11rb`):
//!
//! | trait | X11 | Wayland |
//! |---|---|---|
//! | `PlatformAccessibility` | AT-SPI2 ([`a11y`]) | AT-SPI2, with places from GNOME's shell or KDE's KWin |
//! | `PlatformInput` | XTEST ([`input::X11Input`]) | RemoteDesktop portal ([`input::PortalInput`]) |
//! | physical input (yield, Esc×2) | XInput2 raw events | `/dev/input` (the `input` group) |
//! | `PlatformCapture` | XRender-scaled frames, `GetImage` screenshots ([`capture::X11Capture`]) | portal screenshots only ([`capture::PortalCapture`]) |
//! | `PlatformAudio` | PulseAudio tools, which PipeWire serves too, with `module-echo-cancel` ([`audio`]) | same |
//! | `PlatformOverlay` | override-redirect window ([`overlay`]) | the same through XWayland |
//! | `SecretStore` | Secret Service, read only ([`secret`]) | same |
//!
//! Password fields never leave capture: on X11 they are blacked out (and
//! a screenshot is refused if they cannot be found); on Wayland no
//! screenshot is taken while one shows. [`doctor`] reports what a desktop
//! offers.
//!
//! Tested here against fakes that speak the real protocols (a D-Bus
//! accessibility tree and desktop portal, an X server, the sound tools).
//! It has run live under GNOME and KDE Plasma 6, on X11 and on Wayland.
//! `PLATFORMS.md` lists what that showed, and what still waits for a live
//! desktop.

#![forbid(unsafe_code)]

#[cfg(unix)]
pub mod a11y;
#[cfg(unix)]
pub mod audio;
#[cfg(unix)]
pub mod capture;
pub mod clock;
#[cfg(unix)]
mod dbus;
#[cfg(unix)]
pub mod doctor;
#[cfg(unix)]
pub mod input;
pub mod keys;
#[cfg(unix)]
pub mod kwin;
#[cfg(unix)]
pub mod layout;
pub mod memory;
#[cfg(unix)]
pub mod overlay;
#[cfg(unix)]
mod poll_stop;
#[cfg(unix)]
pub mod portal;
#[cfg(unix)]
pub mod secret;
pub mod session;
#[cfg(unix)]
mod startup;
#[cfg(unix)]
pub mod windows;
#[cfg(all(test, unix))]
mod x11fake;
#[cfg(unix)]
mod xsettings;

/// Platform name used in error messages.
pub const PLATFORM: &str = "Linux";
